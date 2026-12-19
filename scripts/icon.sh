#!/usr/bin/env bash
# App icon tooling around the Icon Composer documents in assets/icon (see docs/IMPLEMENTATION.md, Engineering Traps).
# <icon> is Dito (the app, the default) or DitoUpdater (Contents/Helpers/Dito Updater.app); the compiled icon and its
# ICNS carry that name, so CFBundleIconName and CFBundleIconFile are <icon>.
#   scripts/icon.sh compile <resources-dir> [icon]   build the Liquid Glass icon, with a flat ICNS fallback
#                                                    (DITO_REQUIRE_LAYERED_ICON=1 turns the fallback into an error)
#   scripts/icon.sh compile-cached <resources-dir> [icon]
#   scripts/icon.sh preview [out-dir] [icon]         ictool: render every appearance at 1024, 128, 32 and 16 px
#                                                    (default /tmp/dito-icon-preview/<icon>)
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${DEVELOPER_DIR:-} ]]; then
  DEVELOPER_DIR="$(xcode-select -p 2>/dev/null || true)"
  full_xcode=/Applications/Xcode.app/Contents/Developer
  if [[ ! -x "$DEVELOPER_DIR/usr/bin/actool" && -x "$full_xcode/usr/bin/actool" ]]; then
    DEVELOPER_DIR="$full_xcode"
  fi
fi
export DEVELOPER_DIR
actool="$DEVELOPER_DIR/usr/bin/actool"
ictool="$(dirname "$DEVELOPER_DIR")/Applications/Icon Composer.app/Contents/Executables/ictool"

select_icon() {
  name="${1:-Dito}"
  case "$name" in
    Dito) artwork=assets/icon/AppIcon-1024.png ;;
    DitoUpdater) artwork=assets/icon/DitoUpdater-1024.png ;;
    *)
      echo "error: unknown icon \"$name\" (Dito or DitoUpdater)" >&2
      exit 2
      ;;
  esac
  icon="assets/icon/$name.icon"
}

compile_glass() {
  xcrun actool "$icon" --compile "$1" --app-icon "$name" \
    --development-region en --target-device mac --platform macosx --minimum-deployment-target 26.0 \
    --output-partial-info-plist "$2"
}

compile_flat() {
  local work="$1" size
  mkdir -p "$work/$name.iconset"
  for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$artwork" --out "$work/$name.iconset/icon_${size}x${size}.png" >/dev/null || return
    sips -z "$((size * 2))" "$((size * 2))" "$artwork" \
      --out "$work/$name.iconset/icon_${size}x${size}@2x.png" >/dev/null || return
  done
  iconutil -c icns -o "$work/$name.icns" "$work/$name.iconset"
}

compile_icon() (
  out="$1"
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  mkdir -p "$work/glass" "$out"
  if [[ -x "$actool" ]] && compile_glass "$work/glass" "$work/icon.plist" >"$work/actool.log" 2>&1 &&
    [[ -s "$work/glass/Assets.car" ]]; then
    if [[ ! -s "$work/glass/$name.icns" ]]; then
      compile_flat "$work"
      cp "$work/$name.icns" "$work/glass/$name.icns"
    fi
    cp "$work/glass/Assets.car" "$work/glass/$name.icns" "$out/"
  else
    if [[ -s "$work/actool.log" ]]; then
      cat "$work/actool.log" >&2
    fi
    if [[ "${DITO_REQUIRE_LAYERED_ICON:-}" == 1 ]]; then
      echo "error: the layered $name icon did not compile and DITO_REQUIRE_LAYERED_ICON=1 forbids the flat fallback" \
        "(it needs Xcode 27 or later)." >&2
      exit 1
    fi
    echo "Using the flat $name icon (the layered icon requires a compatible Xcode)." >&2
    compile_flat "$work"
    cp "$work/$name.icns" "$out/"
    # a stale Assets.car would bring the layered icon back
    rm -f "$out/Assets.car"
  fi
)

case "${1:-}" in
  compile)
    select_icon "${3:-}"
    compile_icon "${2:?usage: icon.sh compile <resources-dir> [icon]}"
    ;;
  compile-cached)
    # Same output as compile, reusing target/icon-cache/<icon> unless the .icon document, the flat
    # artwork or the selected actool changed (actool takes ~5s; dev-runner.sh calls this on every cargo run).
    out="${2:?usage: icon.sh compile-cached <resources-dir> [icon]}"
    select_icon "${3:-}"
    cache="target/icon-cache/$name"
    source_sum="$(find "$icon" "$artwork" -type f -exec shasum {} + | sort | shasum | awk '{print $1}')"
    sum="$source_sum-$(/usr/bin/stat -f '%m%z' "$actool" 2>/dev/null || echo no-actool)"
    if [[ "$(cat "$cache/.stamp" 2>/dev/null)" != "$sum" || ! -e "$cache/$name.icns" ]]; then
      rm -rf "$cache"
      compile_icon "$cache"
      echo "$sum" > "$cache/.stamp"
    fi
    mkdir -p "$out"
    if [[ -e "$cache/Assets.car" ]]; then
      cp "$cache/Assets.car" "$cache/$name.icns" "$out/"
    else
      # a stale Assets.car from an earlier layered compile would bring the layered icon back
      rm -f "$out/Assets.car"
      cp "$cache/$name.icns" "$out/"
    fi
    ;;
  preview)
    select_icon "${3:-}"
    out="${2:-/tmp/dito-icon-preview/$name}"
    mkdir -p "$out"
    for rendition in Default Dark ClearLight ClearDark TintedLight TintedDark; do
      tint=()
      [[ $rendition == Tinted* ]] && tint=(--tint-color 0.1 --tint-strength 0.6)
      for size in 1024 128 32 16; do
        "$ictool" "$icon" --export-image --output-file "$out/$rendition-$size.png" --platform macOS \
          --rendition "$rendition" --width "$size" --height "$size" --scale 1 --design-generation 27 \
          ${tint[@]+"${tint[@]}"} >/dev/null
      done
    done
    echo "$out"
    ;;
  *)
    echo "usage: scripts/icon.sh compile|compile-cached <resources-dir> [icon] | preview [out-dir] [icon]" >&2
    exit 2
    ;;
esac
