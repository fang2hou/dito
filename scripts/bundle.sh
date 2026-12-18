#!/usr/bin/env bash
# Build target/bundle/Dito.app and its application resources.
# Signed with CODESIGN_IDENTITY when set (passed to codesign as is, "-" for ad-hoc), otherwise with the
# local identity DITO_CODESIGN_IDENTITY names or pins by SHA-1 (default dito-dev), otherwise ad-hoc.
# A Developer ID Application identity (by name or SHA-1), or DITO_HARDENED_RUNTIME=1, signs for notarization:
# hardened runtime, assets/entitlements.plist and a secure timestamp.
set -euo pipefail
cd "$(dirname "$0")/.."

# shellcheck source=scripts/signing-identity.sh
source scripts/signing-identity.sh

# Stable local signing identity keeps TCC permissions (mic / accessibility / input
# monitoring) across rebuilds; set up once via scripts/certs.sh. Resolved before the build,
# so a duplicate name or an unknown SHA-1 fails at once.
if [[ -z "${CODESIGN_IDENTITY:-}" ]]; then
  local_identity="${DITO_CODESIGN_IDENTITY:-dito-dev}"
  lookup=0
  resolved=$(signing_resolve "$local_identity") || lookup=$?
  case $lookup in
    0) CODESIGN_IDENTITY=${resolved%% *} ;;
    1)
      # Only the default may fall back: a name someone set and mistyped must not ship an ad-hoc build unnoticed.
      if [[ -n "${DITO_CODESIGN_IDENTITY:-}" ]]; then
        echo "error: no valid code-signing identity \"$local_identity\" (DITO_CODESIGN_IDENTITY);" \
          "list them with: security find-identity -v -p codesigning" >&2
        exit 1
      fi
      echo "bundle: no valid code-signing identity \"$local_identity\"; signing ad-hoc (see scripts/certs.sh)" >&2
      CODESIGN_IDENTITY=-
      ;;
    *) exit 1 ;;
  esac
fi

# A SHA-1 says nothing about the certificate, so look its name up; one that resolves to nothing is left to codesign.
is_developer_id() {
  local spec=$1 resolved
  if signing_is_sha1 "$spec"; then
    resolved=$(signing_resolve "$spec" 2>/dev/null) || return 1
    spec=${resolved#* }
  fi
  [[ "$spec" == "Developer ID Application:"* ]]
}

hardened=false
if [[ "${DITO_HARDENED_RUNTIME:-}" == 1 ]] || is_developer_id "$CODESIGN_IDENTITY"; then
  hardened=true
fi

profile="${DITO_BUILD_PROFILE:-release}"
cargo build --locked --profile "$profile" --target-dir target -p dito-app
cargo build --locked --profile "$profile" --target-dir target -p dito-updater --bin dito-updater
app=target/bundle/Dito.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" "$app/Contents/Resources"
cp "target/$profile/dito" "$app/Contents/MacOS/dito"

scripts/icon.sh compile "$app/Contents/Resources"

# The first-run intro film, one file per language (played from Contents/Resources/intro).
mkdir -p "$app/Contents/Resources/intro"
cp assets/intro/*.mp4 "$app/Contents/Resources/intro/"

# shellcheck source=scripts/permission-strings.sh
source scripts/permission-strings.sh
write_permission_strings "$app/Contents/Resources"

cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>ja</string>
  <key>CFBundleName</key><string>Dito</string>
  <key>CFBundleDisplayName</key><string>Dito</string>
  <key>CFBundleIdentifier</key><string>com.fang2hou.dito</string>
  <key>CFBundleExecutable</key><string>dito</string>
  <key>CFBundleIconFile</key><string>Dito</string>
  <key>CFBundleIconName</key><string>Dito</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>0.1.0</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>音声入力のためにマイクを使用します。</string>
  <key>NSAudioCaptureUsageDescription</key><string>会議の書き起こしのためにシステム音声を録音します。</string>
</dict>
</plist>
PLIST

bundle_version=$(scripts/workspace-version.sh --bundle)

# shellcheck source=scripts/updater-app.sh
source scripts/updater-app.sh
write_updater_app "$app/Contents/Helpers" "target/$profile/dito-updater" com.fang2hou.dito.updater \
  "$app/Contents/Resources" "$bundle_version"
updater_app="$app/Contents/Helpers/$UPDATER_APP_NAME"

plutil -replace CFBundleVersion -string "$bundle_version" "$app/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$bundle_version" "$app/Contents/Info.plist"

# without Assets.car, CFBundleIconName would name a missing icon
if [[ ! -s "$app/Contents/Resources/Assets.car" ]]; then
  /usr/libexec/PlistBuddy -c "Delete :CFBundleIconName" "$app/Contents/Info.plist"
fi

if ! "$hardened"; then
  codesign --force --deep --sign "$CODESIGN_IDENTITY" "$app"
  echo "$app"
  exit 0
fi

# The bundle ships no libraries, so both binaries may link only what every Mac has (a Homebrew libomp would not be).
for bin in "$app/Contents/MacOS/dito" "$updater_app/Contents/MacOS/dito-updater"; do
  foreign=$(otool -L "$bin" | tail -n +2 | awk '{print $1}' | grep -vE '^/(System/Library|usr/lib)/' || true)
  if [[ -n "$foreign" ]]; then
    echo "error: $bin links libraries outside the system, which the bundle does not ship:" >&2
    printf '  %s\n' "$foreign" >&2
    exit 1
  fi
done

# Apple's notarization guidance: sign nested code first, inside out, then the bundle, never with --deep. The helper app
# is signed as a bundle, which seals its Info.plist and resources; it needs no entitlements.
sign=(codesign --force --options runtime --sign "$CODESIGN_IDENTITY")
[[ "$CODESIGN_IDENTITY" == - ]] || sign+=(--timestamp)
while IFS= read -r -d '' file; do
  [[ "$file" != "$app/Contents/MacOS/dito" && "$file" != "$updater_app"/* ]] || continue
  if [[ $(file -b "$file") == Mach-O* ]]; then
    "${sign[@]}" "$file"
  fi
done < <(find "$app/Contents" -type f -print0)
"${sign[@]}" "$updater_app"
"${sign[@]}" --entitlements assets/entitlements.plist "$app"
codesign --verify --deep --strict --verbose=2 "$app"
echo "$app"
