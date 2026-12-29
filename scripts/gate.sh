#!/usr/bin/env bash
# Checks what BASE..REV changes: gate.sh [BASE [REV]], from origin/main to HEAD.
set -euo pipefail

cd "$(dirname "$0")/.."
base=${1:-origin/main}
rev=${2:-HEAD}

# The checks run on the files on disk.
same_files() {
  git diff --quiet "$rev" -- && [ -z "$(git ls-files --others --exclude-standard)" ] ||
    { echo "gate: $1 $rev: commit them, or in jj run \`jj new\` on it first" >&2; exit 1; }
}
same_files "the files on disk are not those of"

# Without renames, as a source file moved to a document is a change of code.
files=$(git diff --name-only --no-renames "$base...$rev")
code=
while read -r file; do
  case "$file" in
    "" | *.md | LICENSE | */LICENSE | .github/* | .editorconfig | .gitignore) ;;
    scripts/ship.sh | scripts/gate.sh | scripts/reviewed.sh | scripts/pr.sh | scripts/release-notes.sh)
      [ ! -e "$file" ] || bash -n "$file"
      ;;
    *) code=1 ;;
  esac
done <<<"$files"
if [ -n "$code" ]; then
  ./scripts/check.sh
  # By an edit, or by cargo, which updates a stale Cargo.lock.
  same_files "while the checks ran, files changed from those of"
else
  echo "gate: no code changed: skipping scripts/check.sh"
fi
