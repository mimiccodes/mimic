#!/bin/sh
# Install mimic from this folder (Linux and macOS):
#
#   ./install.sh              # into ~/.mimic/bin, and onto PATH
#   ./install.sh --uninstall  # remove it again (your projects stay)
#
# MIMIC_BIN=/some/dir ./install.sh installs somewhere else.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
home=${MIMIC_HOME:-$HOME/.mimic}
bin=${MIMIC_BIN:-$home/bin}
mark="$home/installed-version"
line="export PATH=\"$bin:\$PATH\""
os=$(uname -s)

# the shell start-up files that set PATH for new terminals
profiles() {
    case "${SHELL:-}" in
    */zsh) echo "$HOME/.zshrc" ;;
    */bash) if [ "$os" = Darwin ]; then echo "$HOME/.bash_profile"; else echo "$HOME/.bashrc"; fi ;;
    */fish) echo "$HOME/.config/fish/config.fish" ;;
    *) echo "$HOME/.profile" ;;
    esac
}

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$bin/mimic" "$bin/mimic-runtime.tar.gz" "$mark"
    for p in $(profiles); do
        if [ -f "$p" ]; then
            grep -v "# added by mimic's install.sh" "$p" > "$p.mimic-tmp" || true
            mv "$p.mimic-tmp" "$p"
        fi
    done
    echo "mimic removed from $bin (the build cache stays in $home/cache; delete it if you like)"
    exit 0
fi

[ -f "$here/mimic" ] || { echo "error: no mimic next to this script" >&2; exit 1; }

# ---- what the system needs -------------------------------------------------
# which CPU this mimic is for, from its header (Mach-O: the CPU type's low
# byte at offset 4; ELF: the machine at offset 18)
byte() { od -An -tx1 -j "$1" -N1 "$here/mimic" | tr -d ' \n'; }
case "$os" in
Darwin) case $(byte 4) in 07) built=x86_64 ;; *) built=arm64 ;; esac ;;
*) case $(byte 18) in b7) built=aarch64 ;; *) built=x86_64 ;; esac ;;
esac
ok=1
case "$os" in
Darwin)
    # (the machine's own: a terminal under Rosetta says x86_64 on Apple silicon)
    machine=$(uname -m)
    [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ] && machine=arm64
    if [ "$built" = x86_64 ]; then
        [ "$machine" = x86_64 ] || echo "note: this mimic is for Intel Macs; on Apple silicon it runs under Rosetta (the macos-arm64 package runs natively)"
    else
        [ "$machine" = arm64 ] || { echo "error: this mimic is for Apple silicon (arm64); use the macos-x86_64 package" >&2; exit 1; }
    fi
    if ! xcode-select -p >/dev/null 2>&1; then
        echo "note: no Xcode Command Line Tools (the macOS SDK): Mimic programs build without them;"
        echo "C code of your own, windows (ui) and the GPU need them: xcode-select --install"
    fi
    ;;
Linux)
    want=$built
    [ "$(uname -m)" = "$want" ] || { echo "error: this mimic is for $want Linux; this machine is $(uname -m)" >&2; exit 1; }
    glibc=$(ldd --version 2>/dev/null | head -1 | grep -oE '[0-9]+\.[0-9]+$' || true)
    if [ -n "$glibc" ]; then
        major=${glibc%.*}
        minor=${glibc#*.}
        if [ "$major" -lt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -lt 28 ]; }; then
            echo "error: this mimic needs glibc 2.28 or newer (Ubuntu 20.04, Debian 10, RHEL 8 or later); this system has $glibc" >&2
            exit 1
        fi
    fi
    if ! command -v cc >/dev/null 2>&1; then
        echo "note: no C compiler (cc): programs are built static, with the C library inside mimic;"
        echo "to link with this system's own (for C code of your own, windows), install one:"
        echo "    sudo apt install build-essential      # Ubuntu, Debian"
        echo "    sudo dnf install gcc                  # Fedora"
    fi
    ;;
*)
    echo "error: use install.cmd on Windows" >&2
    exit 1
    ;;
esac

# ---- an earlier mimic ------------------------------------------------------
new=$("$here/mimic" --version 2>/dev/null | head -1 || true)
old=$(cat "$mark" 2>/dev/null || true)
if [ -z "$old" ] && [ -x "$bin/mimic" ]; then old=$("$bin/mimic" --version 2>/dev/null | head -1 || true); fi
# another mimic first on PATH would hide this one
other=$(command -v mimic 2>/dev/null || true)
if [ -n "$other" ] && [ "$other" != "$bin/mimic" ]; then
    echo "another mimic comes first on PATH: $other ($("$other" --version 2>/dev/null | head -1 || echo "version unknown"))"
    answer=n
    if [ -t 0 ] && [ -w "$(dirname "$other")" ]; then
        printf "remove it, so the new one is used? [y/N] "
        read -r answer || answer=n
    fi
    case "$answer" in
    y | Y | yes)
        rm -f "$other"
        echo "removed $other"
        ;;
    *) echo "kept it. To use the new mimic, remove it (rm $other) or put $bin first on PATH." ;;
    esac
fi

# ---- install ---------------------------------------------------------------
mkdir -p "$bin"
# a new file moved into place, never copied over the old one: macOS keeps
# the signature it checked for a file, so a program rewritten in place is
# killed when it starts ("Killed: 9")
cp "$here/mimic" "$bin/mimic.new"
chmod +x "$bin/mimic.new"
mv -f "$bin/mimic.new" "$bin/mimic"
# a downloaded program is quarantined on macOS
[ "$os" = Darwin ] && xattr -d com.apple.quarantine "$bin/mimic" 2>/dev/null || true
# the runtime prebuilt for this system, read from beside mimic (a missing
# one only makes the first build on this machine compile it)
rm -f "$bin/mimic-runtime.tar.gz"
if [ -f "$here/mimic-runtime.tar.gz" ]; then
    cp "$here/mimic-runtime.tar.gz" "$bin/mimic-runtime.tar.gz.new"
    mv -f "$bin/mimic-runtime.tar.gz.new" "$bin/mimic-runtime.tar.gz"
fi
echo "installed $bin/mimic${old:+ (replacing $old)}"
# what an older mimic built (its runtime, C libraries, imported headers) is
# rebuilt by the new one; projects and installed libraries are not touched
if [ -n "$old" ] && [ "$old" != "$new" ] && [ -d "$home/cache" ]; then
    rm -rf "$home/cache"
    echo "cleared the build cache of the old version ($home/cache)"
fi
echo "$new" > "$mark"

case ":$PATH:" in
*":$bin:"*) ;;
*)
    for p in $(profiles); do
        mkdir -p "$(dirname "$p")"
        if [ "${p##*.}" = fish ]; then
            entry="fish_add_path $bin # added by mimic's install.sh"
        else
            entry="$line # added by mimic's install.sh"
        fi
        if ! grep -qs "# added by mimic's install.sh" "$p"; then
            echo "$entry" >> "$p"
            echo "added $bin to PATH in $p (open a new terminal, or run: $line)"
        fi
    done
    ;;
esac

"$bin/mimic" --version
if [ "$ok" = 1 ]; then
    echo
    echo "ready. Try:  mimic create hello && cd hello && mimic run"
else
    echo
    echo "mimic is installed; install what is listed above, then try:  mimic create hello && cd hello && mimic run"
fi
