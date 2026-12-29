#!/usr/bin/env bash
# Fails when a commit in BASE..REV does not say who reviewed it (AGENTS.md § Shipping a change).
set -euo pipefail

commits=$(git rev-list --reverse "$1..$2")
unreviewed=
for commit in $commits; do
  # A line anywhere, as git reads no trailers from a paragraph that also holds `Fixes #1`.
  # Merges made on GitHub may end lines in CRLF.
  grep -qE '^Reviewed: code-review \([^/()<>]+(/[^/()<>]+)+\)'$'\r''?$' <<<"$(git show -s --format=%B "$commit")" && continue
  # A merge that git makes by itself holds nothing to review.
  if git rev-parse -q --verify "$commit^2" >/dev/null; then
    by_hand=$(git show --remerge-diff --format= "$commit")
    [ -n "$by_hand" ] || continue
  fi
  unreviewed+="  $(git show -s --format='%h %s' "$commit")"$'\n'
done
[ -z "$unreviewed" ] || {
  printf 'no "Reviewed: code-review (<harness>/<model>)" line in:\n%s' "$unreviewed" >&2
  exit 1
}
