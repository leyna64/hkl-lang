#!/bin/sh
# Runs the tests of the compiler.
#
#   ./test.sh                  all cases in tests/cases and the examples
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

[ $failed -eq 0 ] && [ $bad -eq 0 ]
