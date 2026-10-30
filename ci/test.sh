#!/bin/bash
# Everything CI runs, so it reproduces locally. Extra arguments go to `bazel test`.
set -euo pipefail
cd "$(dirname "$0")/.."

bazel build //...
bazel test //... --keep_going --test_output=errors "$@"
