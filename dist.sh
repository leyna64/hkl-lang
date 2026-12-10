#!/bin/sh
# Builds the compiler and the language server for the usual systems, each in an
# archive of its own in dist/.
#
#   ./dist.sh              all of them
#   ./dist.sh linux        only those whose name contains "linux"
#
# It takes zig besides the compiler in build/ (see bootstrap.sh): `zig cc` builds for
# every system from any one, which clang alone does not. What comes out needs nothing
# installed to run; to build programs, the machine it runs on needs clang.
set -e

root=$(cd "$(dirname "$0")" && pwd)
cd "$root"
# On Windows the files do not keep that a program may be run: dist.ps1 writes that
# into the archives itself.
case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) echo "on Windows this is done by dist.ps1" >&2; exit 2 ;;
esac
hklc="build/hklc"
[ -f "$hklc" ] || ./bootstrap.sh

if ! zig version > /dev/null 2>&1; then
    echo "zig is not there: it is what builds for the other systems (https://ziglang.org)" >&2
    exit 2
fi

# The name of each archive, and what zig calls the system. On Linux the C library is
# part of the program (musl), so it runs on every Linux whatever C library that has.
systems="
windows-x64:x86_64-windows-gnu
windows-arm64:aarch64-windows-gnu
linux-x64:x86_64-linux-musl
linux-arm64:aarch64-linux-musl
macos-x64:x86_64-macos
macos-arm64:aarch64-macos
"

# `-s` leaves out the names a debugger would want: the programs are half as big.
export HKL_CC="zig cc -s"
mkdir -p dist
made=0
for entry in $systems; do
    name=${entry%%:*}
    triple=${entry#*:}
    case "$name" in *"$1"*) ;; *) continue ;; esac
    ending=""
    case "$name" in windows*) ending=".exe" ;; esac
    dir="dist/hkl-$name"
    rm -rf "$dir"
    mkdir -p "$dir"
    echo "== $name: the compiler"
    "$hklc" build src/main.hkl --target "$triple" -o "$dir/hklc$ending"
    echo "== $name: the language server"
    "$hklc" build lsp/server/main.hkl --target "$triple" -o "$dir/hkl-lsp$ending"
    cp SPEC.md "$dir/"
    # A zip for Windows; elsewhere a tar, which keeps that the programs may be run.
    if [ -n "$ending" ]; then
        rm -f "dist/hkl-$name.zip"
        if zip -v > /dev/null 2>&1; then
            (cd dist && zip -q -r "hkl-$name.zip" "hkl-$name")
        elif tar --version 2> /dev/null | grep -q bsdtar; then
            # The tar of macOS writes a zip when the name ends that way.
            tar -a -cf "dist/hkl-$name.zip" -C dist "hkl-$name"
        else
            echo "zip is not there: it is what packs the archive for Windows" >&2
            exit 2
        fi
        echo "Built dist/hkl-$name.zip"
    else
        chmod +x "$dir/hklc" "$dir/hkl-lsp"
        tar -czf "dist/hkl-$name.tar.gz" -C dist "hkl-$name"
        echo "Built dist/hkl-$name.tar.gz"
    fi
    rm -rf "$dir"
    made=$((made + 1))
done

if [ $made -eq 0 ]; then
    echo "no system has \"$1\" in its name: windows-x64, windows-arm64, linux-x64, linux-arm64, macos-x64, macos-arm64" >&2
    exit 2
fi
