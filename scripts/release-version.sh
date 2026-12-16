#!/usr/bin/env bash
# Compute or validate a release tag from the existing tags, following the channel rules in
# docs/CONTRIBUTING.md (Releasing). Run it inside the repository with full history and tags.
#
# Usage:
#   scripts/release-version.sh next alpha            print the Alpha tag for RELEASE_COMMIT
#   scripts/release-version.sh next beta [<core>]    print the next Beta tag (open cycle core, else the Alpha core)
#   scripts/release-version.sh next stable [<core>] print the next Stable tag (same default core as a Beta)
#   scripts/release-version.sh check <tag>           validate a Beta or Stable tag that was pushed by hand
#   scripts/release-version.sh check-new <tag>       validate a tag about to be created at RELEASE_COMMIT
#   scripts/release-version.sh channel <tag>         print alpha, beta or stable
#
# Environment: RELEASE_COMMIT (default HEAD) and RELEASE_MAIN_REF (default origin/main).
set -euo pipefail

main_ref=${RELEASE_MAIN_REF:-origin/main}

fail() {
  echo "error: $1" >&2
  exit 1
}

# Sets tag_core, tag_channel and tag_n, or returns 1 when the tag is not a channel tag.
parse_tag() {
  local num='(0|[1-9][0-9]*)'
  [[ $1 =~ ^v($num\.$num\.$num)(-(alpha|beta)\.$num)?$ ]] || return 1
  tag_core=${BASH_REMATCH[1]}
  tag_channel=${BASH_REMATCH[6]:-stable}
  tag_n=${BASH_REMATCH[7]:-0}
}

valid_core() {
  [[ $1 =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]
}

core_key() {
  local major minor patch
  IFS=. read -r major minor patch <<< "$1"
  printf '%09d.%09d.%09d' "$major" "$minor" "$patch"
}

# A string that sorts like SemVer precedence for channel tags: alpha < beta < the release itself.
tag_key() {
  parse_tag "$1" || return 1
  local rank
  case $tag_channel in
    alpha) rank=0 ;;
    beta) rank=1 ;;
    stable) rank=2 ;;
  esac
  printf '%s.%d.%09d' "$(core_key "$tag_core")" "$rank" "$tag_n"
}

bump_patch() {
  local major minor patch
  IFS=. read -r major minor patch <<< "$1"
  printf '%s.%s.%s' "$major" "$minor" "$((patch + 1))"
}

# Channels whose subscribers would see a tag of the given channel, and must see it as newer.
accepts() {
  case $1 in
    alpha) return 0 ;;
    beta) [[ $2 == beta || $2 == stable ]] ;;
    stable) [[ $2 == stable ]] ;;
  esac
}

load_tags() {
  channel_tags=()
  local tag
  while IFS= read -r tag; do
    parse_tag "$tag" && channel_tags+=("$tag")
  done < <(git tag -l 'v*')
  return 0
}

resolve_commit() {
  commit=$(git rev-parse --verify --quiet "${RELEASE_COMMIT:-HEAD}^{commit}") ||
    fail "cannot resolve commit ${RELEASE_COMMIT:-HEAD}"
}

require_on_main() {
  git rev-parse --verify --quiet "$main_ref^{commit}" > /dev/null || fail "cannot resolve $main_ref"
  git merge-base --is-ancestor "$1" "$main_ref" || fail "commit $1 is not on $main_ref"
}

cargo_core() {
  local version
  version=$(git show "$commit:Cargo.toml" | sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p')
  [[ -n $version ]] || fail "no workspace version in Cargo.toml at $commit"
  version=${version%%[-+]*}
  valid_core "$version" || fail "workspace version core $version is not MAJOR.MINOR.PATCH"
  printf '%s' "$version"
}

# The highest core among the given channels, or nothing.
highest_core() {
  local best="" tag
  for tag in "${channel_tags[@]+"${channel_tags[@]}"}"; do
    parse_tag "$tag"
    [[ " $* " == *" $tag_channel "* ]] || continue
    if [[ -z $best || $(core_key "$tag_core") > $(core_key "$best") ]]; then
      best=$tag_core
    fi
  done
  printf '%s' "$best"
}

alpha_core() {
  local base last
  base=$(cargo_core)
  last=$(highest_core beta stable)
  if [[ -n $last ]]; then
    last=$(bump_patch "$last")
    [[ $(core_key "$last") > $(core_key "$base") ]] && base=$last
  fi
  printf '%s' "$base"
}

# The tag must be newer than every other tag its channel's subscribers can see.
require_newest() {
  local new=$1 key channel tag
  key=$(tag_key "$new")
  parse_tag "$new"
  channel=$tag_channel
  for tag in "${channel_tags[@]+"${channel_tags[@]}"}"; do
    [[ $tag == "$new" ]] && continue
    parse_tag "$tag"
    accepts "$channel" "$tag_channel" || continue
    [[ $key > $(tag_key "$tag") ]] || fail "$new is not newer than the existing $tag_channel tag $tag"
  done
}

check_new() {
  local tag=$1
  parse_tag "$tag" || fail "$tag is not v<major>.<minor>.<patch> with an optional -alpha.<n> or -beta.<n>"
  if git rev-parse --verify --quiet "refs/tags/$tag" > /dev/null; then
    fail "tag $tag already exists"
  fi
  require_on_main "$commit"
  require_newest "$tag"
}

check_pushed() {
  local tag=$1
  parse_tag "$tag" || fail "$tag is not v<major>.<minor>.<patch> with an optional -alpha.<n> or -beta.<n>"
  [[ $tag_channel != alpha ]] || fail "$tag is an Alpha tag; Alphas come only from the Release workflow"
  local target
  target=$(git rev-parse --verify --quiet "refs/tags/$tag^{commit}") || fail "tag $tag does not exist"
  require_on_main "$target"
  require_newest "$tag"
}

next_alpha() {
  [[ $# -eq 0 ]] || fail "an Alpha takes no core; its core follows the tags and Cargo.toml"
  printf 'v%s-alpha.%s' "$(alpha_core)" "$(git rev-list --count "$commit")"
}

# The core of an open beta cycle: the highest Beta core when no Stable of that core or newer
# exists yet, or nothing.
open_cycle_core() {
  local beta stable
  beta=$(highest_core beta)
  stable=$(highest_core stable)
  if [[ -n $beta && (-z $stable || $(core_key "$beta") > $(core_key "$stable")) ]]; then
    printf '%s' "$beta"
  fi
}

# The default core of a Beta or Stable: the open cycle, otherwise the Alpha core. An explicit
# core may only move upward from it.
release_core() {
  local floor core
  floor=$(open_cycle_core)
  [[ -n $floor ]] || floor=$(alpha_core)
  core=${1:-$floor}
  valid_core "$core" || fail "core $core is not MAJOR.MINOR.PATCH"
  [[ $(core_key "$core") < $(core_key "$floor") ]] && fail "core $core is older than the default core $floor"
  printf '%s' "$core"
}

next_beta() {
  local core k=0 tag
  core=$(release_core "$@")
  for tag in "${channel_tags[@]+"${channel_tags[@]}"}"; do
    parse_tag "$tag"
    [[ $tag_channel == beta && $tag_core == "$core" && $tag_n -gt $k ]] && k=$tag_n
  done
  printf 'v%s-beta.%s' "$core" "$((k + 1))"
}

next_stable() {
  local last_stable core
  core=$(release_core "$@")
  last_stable=$(highest_core stable)
  if [[ -n $last_stable && ! $(core_key "$core") > $(core_key "$last_stable") ]]; then
    fail "core $core is not newer than the last Stable $last_stable"
  fi
  printf 'v%s' "$core"
}

[[ $# -ge 1 ]] || fail "usage: $0 {next <alpha|beta|stable> [core]|check <tag>|check-new <tag>|channel <tag>}"
command=$1
shift
case $command in
  next)
    [[ $# -ge 1 && $# -le 2 ]] || fail "usage: $0 next <alpha|beta|stable> [core]"
    channel=$1
    shift
    resolve_commit
    load_tags
    case $channel in
      alpha) tag=$(next_alpha "$@") ;;
      beta) tag=$(next_beta "$@") ;;
      stable) tag=$(next_stable "$@") ;;
      *) fail "unknown channel $channel" ;;
    esac
    check_new "$tag"
    printf '%s\n' "$tag"
    ;;
  check-new)
    [[ $# -eq 1 ]] || fail "usage: $0 check-new <tag>"
    resolve_commit
    load_tags
    check_new "$1"
    echo "ok: $1 can be created at $commit" >&2
    ;;
  check)
    [[ $# -eq 1 ]] || fail "usage: $0 check <tag>"
    load_tags
    check_pushed "$1"
    echo "ok: $1 is on $main_ref and newer than every tag its channel accepts" >&2
    ;;
  channel)
    [[ $# -eq 1 ]] || fail "usage: $0 channel <tag>"
    parse_tag "$1" || fail "$1 is not a channel tag"
    printf '%s\n' "$tag_channel"
    ;;
  *) fail "unknown command $command" ;;
esac
