#!/usr/bin/env bash
# Programs built and run on a machine with no C headers and no C compiler
# (docs/plan/no-headers.md), by CI's `no C headers` jobs and the release
# workflow: hello world with `mimic run` and in release, and corpus
# programs in release, their output checked.
#
#   tools/no-headers.sh <folder with mimic and mimic-runtime.tar.gz>
#
# Linux: in a plain ubuntu:24.04 container (no compiler, no C library
# development files). macOS: with the Command Line Tools moved away and an
# empty developer folder (no SDK, no compiler), for the rest of the job.
# Windows: with only Windows' own folders on PATH (the MinGW-w64 mimic
# builds is bundled).
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
PROGRAMS="json crc32 mandelbrot"

checks() {
    local dist=$1 ext=""
    case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) ext=.exe ;; esac
    local m="$dist/mimic$ext"
    local work
    work=$(mktemp -d)
    # a first build on this machine: nothing cached
    export MIMIC_HOME="$work/home"
    unset CC CPATH C_INCLUDE_PATH INCLUDE LIB LIBRARY_PATH SDKROOT
    mim() {
        if [ -n "$ext" ]; then
            PATH="/c/Windows/System32:/c/Windows" "$m" "$@"
        else
            "$m" "$@"
        fi
    }
    built() {
        local e
        e=$(sed -n 's/.*Finished executable → //p')
        if [ -n "$ext" ] && [ -n "$e" ]; then cygpath -u "$e"; else echo "$e"; fi
    }
    printf 'module main\n\nfn main() {\n    print("hello without headers")\n}\n' > "$work/hello.mim"
    [ "$(mim run "$work/hello.mim" < /dev/null | tr -d '\r')" = "hello without headers" ]
    echo "hello (mimic run): ok"
    exe=$(mim build --release "$work/hello.mim" 2>&1 | tee "$work/log" | built) || true
    [ -n "$exe" ] || { cat "$work/log"; exit 1; }
    [ "$("$exe" < /dev/null | tr -d '\r')" = "hello without headers" ]
    echo "hello (release): ok"
    for p in $PROGRAMS; do
        # (in a folder of its own: a file named `json.mim` would hide the
        # standard `json`)
        mkdir "$work/$p"
        cp "$root/bench/$p/main.mim" "$work/$p/main.mim"
        exe=$(mim build --release "$work/$p/main.mim" 2>&1 | tee "$work/log" | built) || true
        [ -n "$exe" ] || { cat "$work/log"; exit 1; }
        "$exe" < /dev/null | tr -d '\r' > "$work/$p.out"
        diff "$root/bench/$p/expected.txt" "$work/$p.out"
        echo "$p (release): ok"
    done
    ls "$MIMIC_HOME/cache/runtime"
    # (Linux here builds with the bundled musl, its runtime compiled from
    # the bundled sources; elsewhere the prebuilt runtime is used)
    if [ "$(uname -s)" != Linux ] && ls "$MIMIC_HOME/cache/runtime" | grep -q '^sources-'; then
        echo "error: the runtime was compiled from source" >&2
        exit 1
    fi
}

if [ "${1:-}" = --inside ]; then
    # (inside the container) nothing of a C toolchain here
    if command -v cc || command -v gcc || command -v clang || [ -e /usr/include/stdio.h ]; then
        echo "error: this container has a C compiler or C headers" >&2
        exit 1
    fi
    checks "$2"
    exit
fi

dist=$(cd "$1" && pwd)
case "$(uname -s)" in
    Linux)
        exec docker run --rm -v "$dist:/dist:ro" -v "$root:/src:ro" ubuntu:24.04 bash /src/tools/no-headers.sh --inside /dist
        ;;
    Darwin)
        # the Command Line Tools moved away and no Xcode selected; the
        # Xcode apps themselves cannot be moved (macOS protects them), so
        # the developer folder is an empty one: xcrun, cc and every other
        # tool of theirs fail, and no SDK can be found
        if [ -d /Library/Developer/CommandLineTools ]; then
            sudo mv /Library/Developer/CommandLineTools /Library/Developer/CommandLineTools.hidden
        fi
        sudo rm -f /var/db/xcode_select_link
        DEVELOPER_DIR=$(mktemp -d)
        export DEVELOPER_DIR
        if xcrun --show-sdk-path 2> /dev/null || cc --version 2> /dev/null; then
            echo "error: an SDK or a C compiler is still in reach" >&2
            exit 1
        fi
        ;;
esac
checks "$dist"
