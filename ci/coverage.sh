#!/bin/bash
# Line and function coverage of kcore's host tests, held to the thresholds in docs/safety/coverage.toml (§7.51).
# rules_rust builds the crate with LLVM's -C instrument-coverage under `bazel coverage`; the gate leaves out
# test code. The table is also written to bazel-bin/tools/safety/coverage.md. Extra arguments go to `bazel coverage`.
set -euo pipefail
cd "$(dirname "$0")/.."

bazel coverage //kernel/kcore:kcore_test --combined_report=lcov '--instrumentation_filter=^//kernel/kcore[:/]' "$@"
report="$(bazel info output_path)/_coverage/_coverage_report.dat"
bazel build //tools/safety:coverage_gate
bazel run //tools/safety:coverage_gate -- "${report}" --markdown "$(bazel info bazel-bin)/tools/safety/coverage.md"
