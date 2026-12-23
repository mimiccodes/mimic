#!/usr/bin/env bash
# Build every golden run-fixture for TARGET into DIR (debug and release),
# with the expected outputs, for tools/run-fixtures.sh on the target machine.
#
#   tools/build-fixtures.sh x86_64-windows winfix
#
# With MIMIC_SHARD=k/n, only every n-th fixture starting at k (CI splits the
# programs over jobs).
set -eu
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
tmpjson=$(mktemp)
trap 'rm -f "$tmpjson" "$tmpjson.err"' EXIT

# the built program's path: the compiler is run twice at most; a run that
# gives no JSON (a crash, a runner hiccup) is said so, with what it printed,
# instead of leaving a decoding error that names nothing
build_one() { # file profile
    local attempt
    for attempt in 1 2; do
        if "$mimic" build "--$2" --target "$target" --emit-json "$1" > "$tmpjson" 2> "$tmpjson.err" && [ -s "$tmpjson" ]; then
            if [ "$attempt" = 2 ]; then
                echo "::warning::$1 ($2): the compiler failed once and passed on the second run"
            fi
            python3 -c 'import json, sys; print(json.load(sys.stdin)["artifacts"][0]["path"])' < "$tmpjson"
            return 0
        fi
        echo "build of $1 ($2) failed (attempt $attempt): exit status and output follow" >&2
        head -c 2000 "$tmpjson" >&2
        head -c 4000 "$tmpjson.err" >&2
    done
    return 1
}

for f in tests/fixtures/run/*.mim; do
    index=$((index + 1))
    [ $((index % shard_n)) -eq "$shard_k" ] || continue
    name=$(basename "$f" .mim)
    case "$skip" in *" $name "*) skipped=$((skipped + 1)); continue ;; esac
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
done
echo "built $(ls "$dir"/*.out | wc -l | tr -d ' ') fixtures for $target into $dir ($skipped not yet for $os)"
