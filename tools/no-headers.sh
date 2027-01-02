#!/usr/bin/env bash
# Programs built and run on a machine with no C headers and no C compiler
# (docs/plan/no-headers.md), by CI's `no C headers` jobs and the release
# workflow: hello world with `mimic run` and in release, and corpus
# programs in release, their output checked.
#
#   tools/no-headers.sh <folder with mimic and mimic-runtime.tar.gz>
#
# Linux: in a plain ubuntu:24.04 container (no compiler, no C library
# development files). macOS: with the Command Line Tools and every Xcode
# moved away, for the rest of the job. Windows: with only Windows' own
# folders on PATH (the MinGW-w64 mimic builds is bundled).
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
    unset CC CPATH C_INCLUDE_PATH INCLUDE LIB LIBRARY_PATH SDKROOT DEVELOPER_DIR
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
    ls "$MIMIC_HOME/cache/runtime" || true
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
        # the SDK (headers, libSystem's stubs) and the compilers out of reach
        [ -d /Library/Developer/CommandLineTools ] && sudo mv /Library/Developer/CommandLineTools /Library/Developer/CommandLineTools.hidden
        for x in /Applications/Xcode*.app; do
            [ -e "$x" ] && sudo mv "$x" "${x%.app}.hidden"
        done
        sudo rm -f /var/db/xcode_select_link
        if [ -e /Library/Developer/CommandLineTools ] || ls -d /Applications/Xcode*.app 2> /dev/null; then
            echo "error: an SDK is still in place" >&2
            exit 1
        fi
        ;;
esac
checks "$dist"
