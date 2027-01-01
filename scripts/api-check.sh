#!/usr/bin/env bash
# Fails when a published API broke since the last release and the version does not say so.
# It sees what was removed or renamed, not a field or argument whose type changed.
set -euo pipefail

cd "$(dirname "$0")/.."

baseline="$(git describe --tags --abbrev=0 --match 'overtick-sdk-v*')"
echo "baseline $baseline"
# `overtick-types` and `overtick-pathfinder` by name: a break there does not show in the SDK's
# re-exports.
cargo semver-checks --baseline-rev "$baseline" \
  -p overtick-types -p overtick-pathfinder -p overtick-engine -p overtick-sdk
