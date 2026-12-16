#!/usr/bin/env bash
# Print the release manifest (releases/v1.json on GitHub Pages) built from the public releases
# of a repository. The schema is described in docs/IMPLEMENTATION.md (Release manifest).
#
# Usage: GH_TOKEN=... scripts/release-manifest.sh <owner/repo>
# RELEASES_JSON=<file> reads the release list from a file instead of the API (for tests).
set -euo pipefail

repo=${1:?usage: $0 <owner/repo>}

if [[ -n ${RELEASES_JSON:-} ]]; then
  releases=$(jq -s 'add // []' "$RELEASES_JSON")
else
  releases=$(gh api --paginate "repos/$repo/releases?per_page=100" | jq -s 'add // []')
fi

manifest=$(jq '
  def channel_tag: "^v(?<core>(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*))(-(?<label>alpha|beta)\\.(?<n>0|[1-9][0-9]*))?$";
  def dmg: .tag_name as $tag | [.assets[] | select(.name == "Dito-\($tag)-macos-arm64.dmg")] | first;
  def sums: [.assets[] | select(.name == "SHA256SUMS.txt")] | first;
  def entry:
    dmg as $dmg
    | {
        version: (.tag_name | ltrimstr("v")),
        tag: .tag_name,
        published_at: .published_at,
        html_url: .html_url,
        notes: (.body // ""),
        asset: {
          name: $dmg.name,
          url: $dmg.browser_download_url,
          size: $dmg.size,
          sha256: (($dmg.digest // "") | if startswith("sha256:") then ltrimstr("sha256:") else null end)
        },
        checksums_url: (sums.browser_download_url // null)
      };
  [ .[]
    | select(.draft | not)
    | select(.tag_name | test(channel_tag))
    | select(dmg != null)
    | (.tag_name | capture(channel_tag)) as $p
    | {
        channel: ($p.label // "stable"),
        key: (($p.core | split(".") | map(tonumber)) + [($p.n // "0") | tonumber]),
        release: entry
      } ]
  | group_by(.channel)
  | map(max_by(.key) | {key: .channel, value: .release})
  | from_entries as $newest
  | {
      schema: 1,
      generated_at: (now | floor | todate),
      channels: {stable: $newest.stable, beta: $newest.beta, alpha: $newest.alpha}
    }
' <<< "$releases")

# Assets uploaded before GitHub reported digests carry none; read those from SHA256SUMS.txt.
for channel in stable beta alpha; do
  entry=$(jq -c --arg c "$channel" '.channels[$c] // empty' <<< "$manifest")
  [[ -n $entry ]] || continue
  [[ $(jq -r '.asset.sha256 // empty' <<< "$entry") ]] && continue
  name=$(jq -r '.asset.name' <<< "$entry")
  sums_url=$(jq -r '.checksums_url // empty' <<< "$entry")
  [[ -n $sums_url ]] || {
    echo "error: $channel release $name has no digest and no SHA256SUMS.txt" >&2
    exit 1
  }
  sha=$(curl -fsSL --retry 3 "$sums_url" | awk -v name="$name" '$2 == name || $2 == "*" name { print $1 }')
  [[ $sha =~ ^[0-9a-f]{64}$ ]] || {
    echo "error: SHA256SUMS.txt of the $channel release has no checksum for $name" >&2
    exit 1
  }
  manifest=$(jq --arg c "$channel" --arg sha "$sha" '.channels[$c].asset.sha256 = $sha' <<< "$manifest")
done

printf '%s\n' "$manifest"
