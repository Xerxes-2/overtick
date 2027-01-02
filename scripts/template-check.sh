#!/usr/bin/env bash
# Checks the bot of `template/` as `cargo generate` makes it, but with the crates of this
# repository.
set -euo pipefail

cd "$(dirname "$0")/.."
root="$PWD"
bot="$root/target/template"

rm -rf "$bot/src" "$bot/tests" "$bot/deploy"
mkdir -p "$bot"
cp -r template/. "$bot"
sed -i.orig 's/{{project-name}}/my-bot/' "$bot/Cargo.toml"
rm "$bot/Cargo.toml.orig" "$bot/rust-toolchain.toml"
{
  echo '[patch.crates-io]'
  for crate in types rules wire pathfinder engine sdk; do
    echo "overtick-$crate = { path = \"$root/overtick-$crate\" }"
  done
} >> "$bot/Cargo.toml"

cd "$bot"
# A patch of another version than asked for is only a warning.
cargo tree --quiet --package overtick-sdk --depth 0 | grep -F "$root/overtick-sdk" || {
  echo "template/ asks for another version of the crates than this repository has" >&2
  exit 1
}
env -u RUSTFMT cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -- -D warnings
cargo test
