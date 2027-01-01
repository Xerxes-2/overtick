#!/usr/bin/env bash
# Fails when a published API broke since the last release and the version does not say so.
# It sees what was removed or renamed, not a field or argument whose type changed.
set -euo pipefail

cd "$(dirname "$0")/.."

check() {
  local baseline="$1"; shift
  echo "baseline $baseline: $*"
  cargo semver-checks --baseline-rev "$baseline" "${@/#/--package=}"
}
# `overtick-types` and `overtick-pathfinder` by name: a break there does not show in the SDK's
# re-exports.
check "$(git describe --tags --abbrev=0 --match 'overtick-sdk-v*')" \
  overtick-types overtick-pathfinder overtick-sdk
# A release of the SDK is one of the engine too.
check "$(git describe --tags --abbrev=0 --match 'overtick-engine-v*' --match 'overtick-sdk-v*')" \
  overtick-engine
