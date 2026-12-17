#!/usr/bin/env bash
# Write the contributor list the About page shows (design:settings/about/contributors) from GitHub.
# Run by hand with an authenticated gh before packaging, then commit the result; the app never fetches the list.
set -euo pipefail
cd "$(dirname "$0")/.."

repo="fang2hou/dito"
out="crates/dito-app/assets/contributors/contributors.json"
# Automation accounts that show up as users rather than bots.
denylist='["claude", "dependabot", "github-actions", "renovate", "copilot"]'
# 32 pt circle at 2x.
avatar_size=64

# Most contributions first, ties by login, so a refresh with no new commits writes the same file.
logins=$(gh api "repos/$repo/contributors" --paginate --slurp | jq -r --argjson denylist "$denylist" '
  add // []
  | map(select(.type != "Bot") | select(.login | ascii_downcase | IN($denylist[]) | not))
  | sort_by(-.contributions, (.login | ascii_downcase))
  | .[] | [.login, .avatar_url] | @tsv')

entries=()
while IFS=$'\t' read -r login avatar; do
  [[ -n "$login" ]] || continue
  name=$(gh api "users/$login" --jq '(.name // "") | gsub("^\\s+|\\s+$"; "")')
  case "$avatar" in
    *\?*) avatar="$avatar&s=$avatar_size" ;;
    *) avatar="$avatar?s=$avatar_size" ;;
  esac
  entries+=("$(jq -n --arg login "$login" --arg name "$name" --arg avatar "$avatar" \
    '{login: $login, name: (if $name == "" then $login else $name end), avatar_url: $avatar}')")
done <<<"$logins"

mkdir -p "$(dirname "$out")"
if ((${#entries[@]})); then
  printf '%s\n' "${entries[@]}" | jq -s '{contributors: .}' >"$out"
else
  jq -n '{contributors: []}' >"$out"
fi
echo "contributors: wrote ${#entries[@]} to $out"
