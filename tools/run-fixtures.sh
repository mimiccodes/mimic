#!/usr/bin/env bash
# Run prebuilt golden-fixture programs and compare their output with the
# expected `.out` files (tools/run-fixtures.py, which says more):
#
#   tools/build-fixtures.sh TARGET DIR   # on the building machine
#   tools/run-fixtures.sh DIR            # on the target machine
set -eu
# (a python3 that runs: on Windows `python3` can be a stub that does not)
py=python3
"$py" -c '' 2>/dev/null || py=python
exec "$py" "$(dirname "$0")/run-fixtures.py" "$@"
