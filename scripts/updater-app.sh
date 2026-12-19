#!/usr/bin/env bash
# The update helper ships as its own app, so the Dock, Cmd-Tab and the menu bar show a localized name instead of the
# executable's file name, and the system draws its icon from Assets.car in every appearance.
# Sourced by bundle.sh and dev-runner.sh:
#   write_updater_app <Contents/Helpers dir> <dito-updater binary> <bundle id> <icon.sh command> <version>
# <icon.sh command> is compile (release bundles) or compile-cached (dev wrappers); the helper gets its own DitoUpdater
# icon, never a copy of the main app's.

UPDATER_APP_NAME="Dito Updater.app"

write_updater_name_strings() {
  local resources=$1 lproj name
  for lproj in ja en zh-Hans zh-Hant ko mn fr; do
    case "$lproj" in
      ja) name='Dito アップデート' ;;
      en) name='Dito Updater' ;;
      zh-Hans) name='Dito 更新程序' ;;
      zh-Hant) name='Dito 更新程式' ;;
      ko) name='Dito 업데이트' ;;
      mn) name='Dito шинэчлэл' ;;
      fr) name='Mise à jour de Dito' ;;
    esac
    mkdir -p "$resources/$lproj.lproj"
    printf 'CFBundleName = "%s";\nCFBundleDisplayName = "%s";\n' "$name" "$name" \
      >"$resources/$lproj.lproj/InfoPlist.strings"
  done
}

write_updater_app() {
  local helpers=$1 binary=$2 bundle_id=$3 icon_command=$4 version=$5
  local app="$helpers/$UPDATER_APP_NAME"
  rm -rf "$app"
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
  cp "$binary" "$app/Contents/MacOS/dito-updater"
  "$(dirname "${BASH_SOURCE[0]}")/icon.sh" "$icon_command" "$app/Contents/Resources" DitoUpdater || return
  write_updater_name_strings "$app/Contents/Resources"
  cat >"$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>ja</string>
  <key>CFBundleLocalizations</key>
  <array>
    <string>ja</string>
    <string>en</string>
    <string>zh-Hans</string>
    <string>zh-Hant</string>
    <string>ko</string>
    <string>mn</string>
    <string>fr</string>
  </array>
  <key>CFBundleName</key><string>Dito アップデート</string>
  <key>CFBundleDisplayName</key><string>Dito アップデート</string>
  <key>CFBundleIdentifier</key><string>BUNDLE_ID</string>
  <key>CFBundleExecutable</key><string>dito-updater</string>
  <key>CFBundleIconFile</key><string>DitoUpdater</string>
  <key>CFBundleIconName</key><string>DitoUpdater</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>0.1.0</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
  local plist="$app/Contents/Info.plist"
  plutil -replace CFBundleIdentifier -string "$bundle_id" "$plist"
  plutil -replace CFBundleVersion -string "$version" "$plist"
  plutil -replace CFBundleShortVersionString -string "$version" "$plist"
  # without Assets.car, CFBundleIconName would name a missing icon, and the helper sets its PNG icon at runtime
  if [[ ! -s "$app/Contents/Resources/Assets.car" ]]; then
    /usr/libexec/PlistBuddy -c "Delete :CFBundleIconName" "$plist"
  fi
  if [[ ! -s "$app/Contents/Resources/DitoUpdater.icns" ]]; then
    /usr/libexec/PlistBuddy -c "Delete :CFBundleIconFile" "$plist"
  fi
}
