#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

# The oracle's native pathfinder is built against the Node of the oracle flake.
if [ -z "${IN_NIX_SHELL:-}" ]; then
  exec nix develop path:./oracle --command "$PWD/scripts/check.sh" "$@"
fi

RUSTFMT="${RUSTFMT:-$(rustup which --toolchain nightly rustfmt)}"
export RUSTFMT

echo "==> rustfmt --check"
cargo fmt --all -- --check

echo "==> clippy (native, all targets)"
cargo clippy --workspace --all-targets --features overtick-blackbox/replay,overtick-blackbox/render -- -D warnings

echo "==> clippy (wasm32, overtick-types + overtick-rules + overtick-wire + overtick-pathfinder + overtick-screeps + overtick-sdk)"
cargo clippy -p overtick-types -p overtick-rules -p overtick-wire -p overtick-pathfinder -p overtick-screeps -p overtick-sdk --target wasm32-unknown-unknown -- -D warnings

echo "==> rustqual (complexity + DRY gate)"
node scripts/qual-gate.mjs

echo "==> published API against the last release"
./scripts/api-check.sh

echo "==> cargo nextest"
cargo nextest run --workspace --features overtick-blackbox/replay,overtick-blackbox/render --no-fail-fast

# nextest runs none of these.
echo "==> doc tests"
cargo test --workspace --features overtick-blackbox/replay,overtick-blackbox/render --doc

echo "==> the template as a project"
./scripts/template-check.sh
