#!/usr/bin/env bash
# pr.sh NUMBER shows what a pull request changes; pr.sh NUMBER HEAD runs the gate over that head
# merged with the newest main. This runs its code on your machine, so review it first.
set -euo pipefail

cd "$(dirname "$0")/.."
number=${1:?usage: pr.sh NUMBER [HEAD]}
reviewed=${2:-}
url=$(git remote get-url origin)

# Kept, so that the next one builds faster.
clone=.scratch/pr
mkdir -p "$clone"
exec 9<"$clone"
flock -n 9 || { echo "pr: another run uses $clone" >&2; exit 1; }
# Else a broken clone would have git reset this checkout in its place.
export GIT_CEILING_DIRECTORIES="$PWD/.scratch"
git init -q "$clone"
cd "$clone"
git fetch -q --tags "$url" +main:refs/gate/main "+pull/$number/head:refs/gate/pr"
head=$(git rev-parse refs/gate/pr)

if [ -z "$reviewed" ]; then
  # 141: the pager was closed before the end.
  git diff refs/gate/main...refs/gate/pr || [ $? = 141 ]
  echo "Reviewed? Then: ./scripts/pr.sh $number $head" >&2
  exit
fi
[ "$reviewed" = "$head" ] || { echo "pr: the pull request is now at $head, not $reviewed" >&2; exit 1; }

git checkout -qf --detach refs/gate/main
git clean -qfd
git -c commit.gpgSign=false merge -q -m "pull request $number" "$head"
./scripts/gate.sh refs/gate/main 9<&-
cat <<END
Merge what was checked, adding \`Fixes #<n>\` and \`Co-authored-by\` lines where they apply:
gh pr merge $number --squash --match-head-commit $head --body 'Reviewed: code-review (<harness>/<model>)'
END
