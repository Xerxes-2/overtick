#!/usr/bin/env bash
# `jj ship [-r REV]`: gates REV (default @) and pushes it as `main`. The alias, once per clone:
#   jj config set --repo aliases.ship '["util", "exec", "--", "bash", "-c", "exec \"$JJ_WORKSPACE_ROOT/scripts/ship.sh\" \"$@\"", "ship"]'
set -euo pipefail

cd "$(dirname "$0")/.."
die() { echo "ship: $*" >&2; exit 1; }
commit() { jj --no-pager log --no-graph -r "exactly($1, 1)" -T commit_id; }

rev=@
while [ $# -gt 0 ]; do
  case "$1" in
    -r) rev=${2:?ship: -r needs a revision}; shift 2 ;;
    *) echo "ship: usage: jj ship [-r REV]" >&2; exit 2 ;;
  esac
done

# Not the local `main`: pull requests merge on GitHub, and a failed push leaves it moved.
jj git fetch
main=$(commit main@origin)
shipped=$(commit "$rev")
[ "$main" != "$shipped" ] || die "main@origin already is $rev"
git merge-base --is-ancestor "$main" "$shipped" ||
  die "$rev does not hold the newest main: jj rebase -b $rev -d main@origin, then review what changed"

./scripts/reviewed.sh "$main" "$shipped"
./scripts/gate.sh "$main" "$shipped"

# Had something else fetched a newer main meanwhile, jj would push over it.
[ "$(commit main@origin)" = "$main" ] || die "main@origin moved while the checks ran"
jj bookmark set main -r "$shipped"
# A failed connection should not cost another run of the checks.
for wait in 2 4 8 16 0; do
  jj git push -b main && exit 0
  [ "$wait" -gt 0 ] || break
  echo "ship: push failed, retrying in ${wait}s" >&2
  sleep "$wait"
done
exit 1
