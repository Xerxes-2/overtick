#!/usr/bin/env bash
# Prints the changelog section of a tag; fails if the tag, version and changelog disagree, or if
# the server at the tag needs a library that is not released.
set -euo pipefail

cd "$(dirname "$0")/.."
tag="$1"
version="${tag##*v}"
repo="https://github.com/${GITHUB_REPOSITORY:-Xerxes-2/overtick}"

declared() {
  git show "$tag:$1" | awk -F'"' -v table="[$2]" '/^\[/ { on = $0 == table } on && /^version *=/ { print $2 }'
}
library="$(declared Cargo.toml workspace.package)"
case "$tag" in
  overtick-sdk-v*) changelog=overtick-sdk/CHANGELOG.md found="$library" ;;
  v*)
    changelog=CHANGELOG.md
    found="$(for crate in overtick{,-server,-runtime-v8,-runtime-wasm}; do
      declared "$crate/Cargo.toml" package
    done | sort -u | xargs)"
    # Users get the library from crates.io, whatever this repository holds.
    git diff --exit-code --stat "overtick-sdk-v$library" "$tag" -- \
      overtick-{types,rules,wire,pathfinder,engine,sdk} ':!*/tests/*' ':!*_tests.rs' ':!*.md' >&2 || {
      echo "the library changed since overtick-sdk-v$library: release it first" >&2
      exit 1
    }
    ;;
  *) echo "$tag is no release" >&2; exit 1 ;;
esac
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
