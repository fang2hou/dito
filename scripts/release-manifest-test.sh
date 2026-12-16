#!/usr/bin/env bash
# Exercise scripts/release-manifest.sh against a synthetic release list. Exits 1 on a mismatch.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/release-manifest.sh"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

asset() {
  printf '{"name":"%s","browser_download_url":"https://example.invalid/%s","size":%s,"digest":"sha256:%s"}' \
    "$1" "$1" "$2" "$(printf '%s' "$1" | shasum -a 256 | cut -d' ' -f1)"
}

release() {
  local tag=$1 draft=$2
  shift 2
  local assets
  assets=$(IFS=,; printf '%s' "$*")
  printf '{"tag_name":"%s","draft":%s,"published_at":"2026-12-16T00:00:00Z","html_url":"https://example.invalid/%s","body":"notes %s","assets":[%s]}' \
    "$tag" "$draft" "$tag" "$tag" "$assets"
}

{
  printf '['
  release v1.0.0 false "$(asset Dito-v1.0.0-macos-arm64.dmg 10)" "$(asset SHA256SUMS.txt 1)"
  printf ','
  release v1.0.1-beta.1 false "$(asset Dito-debug-macos-arm64.dmg 99)" "$(asset Dito-v1.0.1-beta.1-macos-arm64.dmg 20)"
  printf ','
  release v1.0.1-beta.2 false "$(asset Dito-debug-macos-arm64.dmg 99)"
  printf ','
  release v1.0.2-alpha.9 false "$(asset Dito-v1.0.2-alpha.9-macos-arm64.dmg 30)"
  printf ','
  release v1.0.2-alpha.10 true "$(asset Dito-v1.0.2-alpha.10-macos-arm64.dmg 40)"
  printf ','
  release v1.0.2-rc.1 false "$(asset Dito-v1.0.2-rc.1-macos-arm64.dmg 50)"
  printf ']'
} > "$dir/releases.json"

actual=$(RELEASES_JSON="$dir/releases.json" "$script" example/dito |
  jq -c '.channels | map_values(if . then [.tag, .asset.name, .asset.size, (.checksums_url != null)] else null end)')
expected='{"stable":["v1.0.0","Dito-v1.0.0-macos-arm64.dmg",10,true],"beta":["v1.0.1-beta.1","Dito-v1.0.1-beta.1-macos-arm64.dmg",20,false],"alpha":["v1.0.2-alpha.9","Dito-v1.0.2-alpha.9-macos-arm64.dmg",30,false]}'

printf '| Scenario | Result |\n| --- | --- |\n'
printf '| stable: plain release with checksums | %s |\n' "$(jq -c .stable <<< "$actual")"
printf '| beta: canonical DMG beside another arm64 DMG; beta.2 has only the other DMG | %s |\n' "$(jq -c .beta <<< "$actual")"
printf '| alpha: newer draft and rc releases ignored | %s |\n' "$(jq -c .alpha <<< "$actual")"
if [[ $actual != "$expected" ]]; then
  echo "release-manifest tests: expected $expected" >&2
  exit 1
fi
echo "release-manifest tests: all passed"
