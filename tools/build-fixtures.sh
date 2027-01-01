#!/usr/bin/env bash
# Build every golden run-fixture for TARGET into DIR (debug and release),
# with the expected outputs, for tools/run-fixtures.sh on the target machine.
#
#   tools/build-fixtures.sh x86_64-windows winfix
#
# With MIMIC_SHARD=k/n, only every n-th fixture starting at k (CI splits the
# programs over jobs). The programs build one per core at a time
# (MIMIC_FIXTURE_JOBS sets how many), the first alone so that what every
# build shares (the runtime, the C library) is built once.
set -eu
one=""
if [ "$1" = --one ]; then one=$4; shift; fi
target=$1
dir=$2
mimic=${MIMIC:-target/release/mimic}
mkdir -p "$dir/debug" "$dir/release"
# the target's OS word (windows, linux, …): <name>.<os>.out is the expected
# output where it differs (<name>.musl.out for static Linux), and
# not-yet-<os>.txt lists what cannot run yet
what=$target
[ "$target" = native ] && what=$(uname -s | tr '[:upper:]' '[:lower:]')
case "$what" in
*windows* | mingw* | msys* | cygwin*) os=windows ;;
*linux*) os=linux ;;
*apple* | *macos* | darwin*) os=macos ;;
*) os=other ;;
esac
skip=" $(grep -v '^#' "tests/fixtures/run/not-yet-$os.txt" 2>/dev/null | tr '\n' ' ') "
skipped=0
shard_k=0
shard_n=1
if [ -n "${MIMIC_SHARD:-}" ]; then
    shard_k=${MIMIC_SHARD%/*}
    shard_n=${MIMIC_SHARD#*/}
fi
index=-1

# the built program's path; a build that gives no JSON (a crash) fails with
# the program's name and what the compiler printed. No retry: the compiler is
# deterministic, so a crash that passes on a second run is a bug to fix (as
# the freed-memory crash of #481 was), not one to hide
build_one() { # file profile
    tmpjson=$(mktemp)
    trap 'rm -f "$tmpjson" "$tmpjson.err"' EXIT
    if "$mimic" build "--$2" --target "$target" --emit-json "$1" > "$tmpjson" 2> "$tmpjson.err" && [ -s "$tmpjson" ]; then
        python3 -c 'import json, sys; print(json.load(sys.stdin)["artifacts"][0]["path"])' < "$tmpjson"
        return 0
    fi
    echo "::error::build of $1 ($2) failed: its output follows" >&2
    head -c 2000 "$tmpjson" >&2
    head -c 4000 "$tmpjson.err" >&2
    return 1
}

# one fixture, both profiles, with its expected output (the --one mode)
build_fixture() { # file
    f=$1
    name=$(basename "$f" .mim)
    for profile in debug release; do
        exe=$(build_one "$f" "$profile")
        cp "$exe" "$dir/$profile/"
    done
    # static Linux (musl) first: what static programs cannot do (load OpenSSL)
    if [ "$os" = linux ] && [ "${target#*musl}" != "$target" ] && [ -f "tests/fixtures/run/$name.musl.out" ]; then
        cp "tests/fixtures/run/$name.musl.out" "$dir/$name.out"
    elif [ -f "tests/fixtures/run/$name.$os.out" ]; then
        cp "tests/fixtures/run/$name.$os.out" "$dir/$name.out"
    else
        cp "tests/fixtures/run/$name.out" "$dir/"
    fi
}
if [ -n "$one" ]; then
    build_fixture "$one"
    exit 0
fi

list=()
for f in tests/fixtures/run/*.mim; do
    index=$((index + 1))
    [ $((index % shard_n)) -eq "$shard_k" ] || continue
    name=$(basename "$f" .mim)
    case "$skip" in *" $name "*) skipped=$((skipped + 1)); continue ;; esac
    list+=("$f")
done
jobs=${MIMIC_FIXTURE_JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 2)}
if [ "${#list[@]}" -gt 0 ]; then
    build_fixture "${list[0]}"
    # (xargs: 123 when a build failed; each failure has printed its error)
    printf '%s\n' "${list[@]:1}" | xargs -P "$jobs" -I{} "$0" --one "$target" "$dir" {}
fi
echo "built $(ls "$dir"/*.out | wc -l | tr -d ' ') fixtures for $target into $dir ($skipped not yet for $os)"
