#!/bin/sh
# Runs the tests of the compiler.
#
#   ./test.sh                  all cases in tests/cases, the examples, and the bootstrap
#   ./test.sh --accept         write what the compiler does now to the .expect files
#   ./test.sh switch           only the cases whose name contains "switch"
#
# It builds the compiler first if build/hklc is not there (see bootstrap.sh).
set -e

root=$(cd "$(dirname "$0")" && pwd)
cd "$root"
suffix=""
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) suffix=".exe" ;; esac
hklc="build/hklc$suffix"
[ -f "$hklc" ] || ./bootstrap.sh

"$hklc" build tests/runner.hkl -o "build/runner$suffix"
failed=0
"build/runner$suffix" "$hklc" "$@" || failed=1
if [ $# -gt 0 ]; then
    exit $failed
fi

# Every example is a program the compiler accepts.
bad=0
count=0
for example in $(find examples -name "*.hkl" -not -path "*/build/*"); do
    # A file that belongs to a package is checked through the package's main file.
    if [ "$(basename "$example")" != main.hkl ] && [ -f "$(dirname "$example")/hkl.toml" ]; then
        continue
    fi
    count=$((count + 1))
    if ! "$hklc" check "$example" > /dev/null 2>&1; then
        echo "FAILED example $example"
        bad=$((bad + 1))
    fi
done
echo "$((count - bad)) of $count examples are accepted"

# The code in bootstrap/ is what the compiler writes for its own source.
stale=0
for system in windows linux macos; do
    for kind in ir ir-typed; do
        name="hklc-$system.ll"
        [ $kind = ir-typed ] && name="hklc-$system-typed.ll"
        if [ ! -f "bootstrap/$name" ]; then
            stale=1
            continue
        fi
        "$hklc" $kind --target $system src/main.hkl > "build/$name"
        cmp -s "build/$name" "bootstrap/$name" || stale=1
        rm -f "build/$name"
    done
done
if [ $stale -eq 1 ]; then
    echo "bootstrap/ is behind src/: run ./bootstrap.sh update and commit it"
else
    echo "bootstrap/ is up to date"
fi

[ $failed -eq 0 ] && [ $bad -eq 0 ]
