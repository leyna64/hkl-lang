#!/bin/sh
# Builds the hkl compiler without any other compiler than clang.
#
#   ./bootstrap.sh            build/hklc from the code in bootstrap/ and src/
#   ./bootstrap.sh update     ... and write the compiler's own code to bootstrap/ anew
#
# The compiler is written in hkl (src/), so it takes a compiler to build it. bootstrap/
# holds the LLVM IR that the compiler writes for its own source, once per system:
# clang turns that into a first compiler, which then builds the real one from src/.
# `update` writes the code for every system, not only for this one.
set -e

root=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$root/build"

case "$(uname -s)" in
    Linux) system=linux ;;
    Darwin) system=macos ;;
    MINGW* | MSYS* | CYGWIN*) system=windows ;;
    *) echo "this system is not known to the bootstrap: $(uname -s)" >&2; exit 2 ;;
esac

# LLVM 15 and later want pointers written as `ptr`; before that as `i8*`.
clang=${HKL_CC:-clang}
major=$($clang --version | sed -n 's/.*version \([0-9][0-9]*\).*/\1/p' | head -n 1)
if [ "${major:-15}" -ge 15 ]; then ir="hklc-$system.ll"; else ir="hklc-$system-typed.ll"; fi

if [ ! -f "$root/bootstrap/$ir" ]; then
    echo "bootstrap/$ir is not there: './bootstrap.sh update' on a machine that has" >&2
    echo "the compiler writes it." >&2
    exit 2
fi

suffix=""
[ "$system" = windows ] && suffix=".exe"
libs=""
[ "$system" = windows ] || libs="-lm -pthread"

echo "== stage 0: clang builds bootstrap/$ir"
$clang -w -O1 "$root/bootstrap/$ir" -o "$root/build/hklc0$suffix" $libs
echo "== stage 1: it builds the compiler from src/"
"$root/build/hklc0$suffix" build "$root/src/main.hkl" -o "$root/build/hklc1$suffix"
echo "== stage 2: the compiler builds itself"
"$root/build/hklc1$suffix" build "$root/src/main.hkl" -o "$root/build/hklc$suffix"
rm -f "$root/build/hklc0$suffix" "$root/build/hklc1$suffix"

if [ "$1" = update ]; then
    for other in windows linux macos; do
        echo "== writing bootstrap/hklc-$other.ll"
        "$root/build/hklc$suffix" ir --target $other "$root/src/main.hkl" > "$root/bootstrap/hklc-$other.ll"
        echo "== writing bootstrap/hklc-$other-typed.ll"
        "$root/build/hklc$suffix" ir-typed --target $other "$root/src/main.hkl" > "$root/bootstrap/hklc-$other-typed.ll"
    done
    echo "bootstrap/ is up to date: commit it."
fi
echo "Built $root/build/hklc$suffix"
