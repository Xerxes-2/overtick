#!/usr/bin/env bash
# Prints the changelog section of a tag; fails if the tag, version and changelog disagree, or if
# what is at the tag needs crates that are not released.
set -euo pipefail

cd "$(dirname "$0")/.."
tag="$1"
version="${tag##*v}"
repo="https://github.com/${GITHUB_REPOSITORY:-Xerxes-2/overtick}"

declared() {
  git show "${3:-$tag}:$1" | awk -F'"' -v table="[$2]" '/^\[/ { on = $0 == table } on && /^version *=/ { print $2 }'
}
# Users get these from crates.io, whatever this repository holds.
released() {
  git diff --exit-code --stat "$1" "$tag" -- "${@:2}" ':!*/tests/*' ':!*_tests.rs' ':!*.md' >&2 || {
    echo "$1 is not what $tag holds: release it first" >&2
    exit 1
  }
}
sdk="$(declared Cargo.toml workspace.package)"
engine="$(declared overtick-engine/Cargo.toml package)"
case "$tag" in
  overtick-sdk-v*) changelog=overtick-sdk/CHANGELOG.md found="$sdk" ;;
  overtick-engine-v*)
    changelog=overtick-engine/CHANGELOG.md found="$engine"
    released "overtick-sdk-v$sdk" overtick-{types,rules,pathfinder}
    ;;
  v*)
    changelog=CHANGELOG.md
    found="$(for crate in overtick{,-server,-runtime-v8,-runtime-wasm}; do
      declared "$crate/Cargo.toml" package
    done | sort -u | xargs)"
    released "overtick-sdk-v$sdk" overtick-{types,rules,wire,pathfinder,sdk}
    released "overtick-engine-v$engine" overtick-engine
    ;;
  *) echo "$tag is no release" >&2; exit 1 ;;
esac
# Cargo refuses an SDK beside an engine that was released with other `overtick-types`.
if [ "$(declared Cargo.toml workspace.package "overtick-engine-v$engine")" != "$sdk" ]; then
  echo "overtick-engine-v$engine is not released with overtick-types $sdk" >&2
  exit 1
fi
if [ "$found" != "$version" ]; then
  echo "$tag holds version $found" >&2
  exit 1
fi

# A release page keeps line breaks and has no base for relative links, unlike a file.
notes="$(git show "$tag:$changelog" |
  awk -v version="$version" '
    /^## / { on = $2 == version && $4 ~ /^[0-9]+-[0-9]+-[0-9]+$/; next }
    !on { next }
    /^$/ || /^- / || /^\*\*/ { if (line != "") print line; line = $0; if ($0 == "") print ""; next }
    { sub(/^ +/, ""); line = line == "" ? $0 : line " " $0 }
    END { if (line != "") print line }' |
  sed -E -e "s#\]\(/([^):]+)\)#](${repo}/blob/${tag}/\1)#g" \
    -e "s#\]\(([^):]+)\)#](${repo}/blob/${tag}/$(dirname "$changelog")/\1)#g")"
if [ -z "$notes" ]; then
  echo "$changelog has no dated section for $version" >&2
  exit 1
fi
printf '%s\n' "$notes"
