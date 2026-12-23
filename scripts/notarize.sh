#!/usr/bin/env bash
# Notarize a Developer ID signed DMG, staple the ticket, and check that Gatekeeper accepts the DMG and the app in it.
# Authenticates with an App Store Connect API key: APPLE_NOTARY_KEY_ID, APPLE_NOTARY_ISSUER_ID and either
# APPLE_NOTARY_KEY_PATH (the .p8 file) or APPLE_NOTARY_KEY_BASE64 (its contents in base64).
#
# Usage: scripts/notarize.sh target/dist/Dito-v<version>-macos-<arch>.dmg
set -euo pipefail

fail() {
  echo "error: $1" >&2
  exit 1
}

dmg=${1:-}
[[ -n "$dmg" ]] || fail "usage: scripts/notarize.sh <dmg>"
[[ -f "$dmg" ]] || fail "$dmg does not exist"
key_id=${APPLE_NOTARY_KEY_ID:-}
issuer=${APPLE_NOTARY_ISSUER_ID:-}
[[ -n "$key_id" && -n "$issuer" ]] || fail "set APPLE_NOTARY_KEY_ID and APPLE_NOTARY_ISSUER_ID"

work=$(mktemp -d)
mount="$work/volume"
mounted=false
cleanup() {
  if "$mounted"; then
    hdiutil detach "$mount" -quiet || hdiutil detach "$mount" -force -quiet || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

if [[ -n "${APPLE_NOTARY_KEY_PATH:-}" ]]; then
  key=$APPLE_NOTARY_KEY_PATH
  [[ -f "$key" ]] || fail "APPLE_NOTARY_KEY_PATH does not name a file"
elif [[ -n "${APPLE_NOTARY_KEY_BASE64:-}" ]]; then
  key="$work/AuthKey_$key_id.p8"
  (umask 077 && printf '%s' "$APPLE_NOTARY_KEY_BASE64" | base64 --decode >"$key")
else
  fail "set APPLE_NOTARY_KEY_PATH or APPLE_NOTARY_KEY_BASE64"
fi
auth=(--key "$key" --key-id "$key_id" --issuer "$issuer")

# notarytool exits non-zero for a rejected submission too, so read the verdict from its JSON either way.
result="$work/submit.json"
xcrun notarytool submit "$dmg" "${auth[@]}" --wait --timeout 20m --output-format json >"$result" || true
id=$(plutil -extract id raw -o - "$result" 2>/dev/null || true)
status=$(plutil -extract status raw -o - "$result" 2>/dev/null || true)
if [[ -z "$id" ]]; then
  cat "$result" >&2
  fail "notarytool returned no submission id"
fi
echo "notarize: submission $id finished as ${status:-unknown}" >&2
if [[ "$status" != Accepted ]]; then
  echo "notarize: log of submission $id:" >&2
  xcrun notarytool log "$id" "${auth[@]}" >&2 || true
  fail "notarization of $dmg was not accepted (${status:-no status})"
fi

xcrun stapler staple "$dmg"
xcrun stapler validate "$dmg"
spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"

hdiutil attach "$dmg" -nobrowse -readonly -noautoopen -mountpoint "$mount" -quiet
mounted=true
apps=("$mount"/*.app)
[[ -d "${apps[0]}" ]] || fail "$dmg holds no app"
codesign --verify --deep --strict --verbose=2 "${apps[0]}"
spctl --assess --type execute --verbose=2 "${apps[0]}"
echo "$dmg"
