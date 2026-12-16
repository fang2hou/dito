#!/usr/bin/env bash
# Exercise scripts/release-version.sh against a throwaway repository with synthetic tags and
# print one row per scenario. Exits 1 if any scenario computes an unexpected result.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/release-version.sh"
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
cd "$repo"

export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.invalid
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.invalid
export GIT_CONFIG_NOSYSTEM=1 HOME=$repo
export RELEASE_MAIN_REF=main
unset RELEASE_COMMIT

git init -q -b main
failures=0

set_version() {
  printf '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "%s"\nedition = "2024"\n' "$1" > Cargo.toml
  git add Cargo.toml
  git commit -q --allow-empty -m "version $1"
}

commit() {
  git commit -q --allow-empty -m "change"
}

reset_tags() {
  local tag
  for tag in $(git tag -l); do git tag -d "$tag" > /dev/null; done
}

tag() {
  local name
  for name in "$@"; do git tag "$name"; done
}

count() {
  git rev-list --count HEAD
}

# expect <scenario> <expected tag or "refused"> <release-version.sh args...>
expect() {
  local scenario=$1 expected=$2 actual
  shift 2
  if actual=$("$script" "$@" 2> /dev/null); then
    :
  else
    actual=refused
  fi
  local mark=ok
  if [[ $actual != "$expected" ]]; then
    mark="FAIL (expected $expected)"
    failures=$((failures + 1))
  fi
  printf '| %s | %s | %s | %s |\n' "$scenario" "\`$*\`" "$actual" "$mark"
}

printf '| Scenario | Command | Result | Check |\n| --- | --- | --- | --- |\n'

set_version 1.0.0-alpha.1
commit
commit
expect "no tags" "v1.0.0-alpha.3" next alpha
expect "no tags" "v1.0.0-beta.1" next beta
expect "no tags" "v1.0.0" next stable

reset_tags
git tag v1.0.0-alpha.1 HEAD~2
expect "only alpha.1" "v1.0.0-alpha.$(count)" next alpha
expect "only alpha.1, stable with no beta" "v1.0.0" next stable
expect "pushed alpha.1 is valid" "" check v1.0.0-alpha.1

commit
tag v1.0.0-beta.1
commit
expect "after beta cut 1.0.0-beta.1" "v1.0.1-alpha.$(count)" next alpha
expect "after beta cut, hand-pushed old-core alpha" "refused" check-new "v1.0.0-alpha.$(count)"
expect "second beta cut" "v1.0.1-beta.1" next beta
expect "beta core override below the Alpha core" "refused" next beta 1.0.0
expect "beta core override 1.1.0" "v1.1.0-beta.1" next beta 1.1.0
expect "beta core override malformed" "refused" next beta 1.1
expect "stable after beta 1.0.0-beta.1" "v1.0.0" next stable

commit
tag v1.0.1-beta.1
commit
tag v1.0.1-beta.2
commit
expect "multiple betas, hand-pushed beta.2" "v1.0.2-alpha.$(count)" next alpha
expect "multiple betas, next beta moves to the Alpha core" "v1.0.2-beta.1" next beta
expect "stable after multiple betas" "v1.0.1" next stable

tag v1.0.1
commit
expect "after stable 1.0.1" "v1.0.2-alpha.$(count)" next alpha
expect "after stable 1.0.1" "v1.0.2-beta.1" next beta
expect "stable with no newer beta" "v1.0.2" next stable
expect "stable core override equal to last stable" "refused" next stable 1.0.1
expect "stable core override 2.0.0" "v2.0.0" next stable 2.0.0
expect "pushed stable older than last stable" "refused" check v1.0.0

reset_tags
tag v1.0.0-alpha.1 v1.0.0-beta.1 v1.0.0-beta.2
expect "beta override to an existing beta core" "refused" next beta 1.0.0
git tag -d v1.0.0-beta.1 v1.0.0-beta.2 > /dev/null
tag v1.0.0-beta.1
expect "pushed beta after an alpha of the same core" "" check v1.0.0-beta.1

reset_tags
commit
tag "v1.0.0-alpha.$(count)"
expect "existing tag refusal" "refused" next alpha
expect "existing tag refusal" "refused" check-new "v1.0.0-alpha.$(count)"

reset_tags
set_version 1.2.0
tag v1.0.0
expect "Cargo.toml core above the last release" "v1.2.0-alpha.$(count)" next alpha
tag v1.2.0-beta.1
expect "Cargo.toml core equal to the last beta" "v1.2.1-alpha.$(count)" next alpha

reset_tags
git switch -q -c side
commit
expect "commit not on main" "refused" next alpha
git switch -q main
expect "unknown prerelease label" "refused" check-new v1.0.0-rc.1
expect "channel of a beta tag" "beta" channel v1.0.0-beta.3

echo
if ((failures)); then
  echo "release-version tests: $failures failed" >&2
  exit 1
fi
echo "release-version tests: all passed"
