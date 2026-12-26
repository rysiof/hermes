#!/bin/bash
# Everything CI runs, so it reproduces locally. Extra arguments go to `bazel test`. A test that would be passed over for
# want of something on the host fails here: README.md lists what that is.
set -euo pipefail
cd "$(dirname "$0")/.."

bazel build //...
bazel test //... --keep_going --test_output=errors --test_env=HERMES_NO_SKIP=1 "$@"
