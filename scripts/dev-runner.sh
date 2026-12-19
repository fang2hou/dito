#!/usr/bin/env bash
# Cargo runner (wired in .cargo/config.toml): re-sign the freshly built binary with
# the local dev identity before executing it, so TCC grants survive rebuilds.
# Falls back to running unsigned when the identity is not set up (scripts/certs.sh).
# DITO_CODESIGN_IDENTITY names the identity (default dito-dev) or pins it by its 40-hex SHA-1;
# DITO_DEV_APP_PATH keeps the app wrapper at one persistent path instead of one per run.
#
# The main app runs through a minimal .app wrapper launched via LaunchServices (`open`):
#   - a bare executable has no Info.plist, and macOS then denies the microphone silently
#     (no usage description, no prompt);
#   - TCC prompts are only attributed to LaunchServices-launched apps; a shell-exec'd
#     binary is attributed to its parent terminal instead, which suppresses the prompt
#     (and "open System Settings" alike).
# The wrapper is signed with the dev bundle id (com.fang2hou.dito-dev), so its TCC grants are
# its own and never mix with the installed app's. stdout/stderr are captured to a file via
# `open --stdout` and tailed back, so `--log-sink` output still reaches the caller.
set -euo pipefail

bin="$1"; shift

# shellcheck source=scripts/signing-identity.sh
source "$(dirname "$0")/signing-identity.sh"

identity="${DITO_CODESIGN_IDENTITY:-dito-dev}"
# Debug builds have their own id (dito_core::identity), so permissions, config and keys never mix with the
# installed app.
bundle_id=com.fang2hou.dito-dev

# Resolved before anything is built, so a duplicate name or an unknown SHA-1 stops the run with nothing left behind.
signing_sha1="" signing_name="" lookup=0
resolved=$(signing_resolve "$identity") || lookup=$?
case $lookup in
  0) signing_sha1=${resolved%% *} signing_name=${resolved#* } ;;
  1) echo "dev-signing: identity \"$identity\" not found; run scripts/certs.sh to stop TCC permission resets" >&2 ;;
  *) exit 1 ;;
esac

# The grants of an existing bundle stay bound to the certificate it was signed with: say so when that is not the one
# this run signs with, as a re-created or duplicated identity otherwise only shows as permissions that stop working.
warn_on_other_certificate() {
  local app=$1 requirement fingerprint id
  [[ -n "$signing_sha1" && -d "$app" ]] || return 0
  requirement=$(codesign -dr - "$app" 2>/dev/null || true)
  fingerprint=$(printf '%s\n' "$requirement" | sed -nE 's/.*certificate (root|leaf) = H"([0-9a-fA-F]{40})".*/\2/p' |
    tr '[:lower:]' '[:upper:]')
  [[ -n "$fingerprint" && "$fingerprint" != "$signing_sha1" ]] || return 0
  id=$(printf '%s\n' "$requirement" | sed -nE 's/.*designated => identifier "([^"]+)".*/\1/p')
  if [[ "$id" == "$bundle_id" ]]; then
    echo "dev-signing: warning: $app ($id) is signed with SHA-1 $fingerprint, this run with $signing_sha1;" \
      "grants made with the old certificate no longer match: tccutil reset All $id, then allow them again" >&2
  else
    echo "dev-signing: warning: $app (${id:-unknown id}) is signed with SHA-1 $fingerprint, this run with" \
      "$signing_sha1; that app keeps its own grants, but the identity changed since it was signed: reinstall with" \
      "mise run release:install, then tccutil reset All ${id:-<its bundle id>} and allow its permissions again" >&2
  fi
}

if [[ "$(basename "$bin")" == dito ]]; then
  checkout="$(cd "$(dirname "$0")/.." && pwd)"
  # A wrapper per run, named by this runner's pid: a second instance must not rewrite the bundle a running one
  # executes. TCC keys its grants on the bundle id and the signature, not the path, so they still hold.
  bundles="$(cd "$(dirname "$bin")/.." && pwd)/bundle"
  for stale in "$bundles"/dev-*; do
    [[ -d "$stale" ]] || continue
    kill -0 "${stale##*/dev-}" 2>/dev/null || rm -rf "$stale"
  done

  # DITO_DEV_APP_PATH opts into one persistent wrapper, so a grant added by hand in System Settings keeps pointing at
  # an app that exists. It replaces only an earlier Dito dev wrapper, and only while no instance runs from it; checked
  # again just before the swap, as another run may have launched from it while this one was building.
  ensure_stable_app_replaceable() {
    local existing_id
    [[ -e "$stable_app" || -L "$stable_app" ]] || return 0
    existing_id=$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$stable_app/Contents/Info.plist" \
      2>/dev/null || true)
    if [[ -L "$stable_app" || ! -d "$stable_app" || "$existing_id" != "$bundle_id" ]]; then
      echo "error: $stable_app exists and is not a Dito dev wrapper ($bundle_id); refusing to replace it" >&2
      exit 1
    fi
    if [[ -n "$(lsof -t "$stable_app/Contents/MacOS/dito" 2>/dev/null || true)" ]]; then
      echo "error: another run is using $stable_app; quit it first, or unset DITO_DEV_APP_PATH" >&2
      exit 1
    fi
  }
  stable_app="${DITO_DEV_APP_PATH:-}"
  if [[ -n "$stable_app" ]]; then
    stable_app=${stable_app%/}
    if [[ "$stable_app" != /* || "$stable_app" != *.app || "$(basename "$stable_app")" == .app ]]; then
      echo "error: DITO_DEV_APP_PATH must be an absolute path to a .app bundle, such as" \
        "\$HOME/Applications/DitoDev.app (got \"$DITO_DEV_APP_PATH\")" >&2
      exit 1
    fi
    ensure_stable_app_replaceable
  fi

  for existing in ${stable_app:+"$stable_app"} "$HOME/Applications/Dito.app" "$checkout/target/bundle/Dito.app"; do
    warn_on_other_certificate "$existing"
  done

  if [[ -n "$stable_app" ]]; then
    # Built beside the stable path and moved in once signed, so a failed build never leaves a half-made wrapper there.
    mkdir -p "$(dirname "$stable_app")"
    build_dir="$(mktemp -d "$(dirname "$stable_app")/.DitoDev-build.XXXXXX")"
  else
    build_dir="$bundles/dev-$$"
  fi
  app="$build_dir/DitoDev.app"
  log="" errors="" tail_pid=""
  # Stops the instance this run started and no other: besides `tail`, it is the one process that holds this run's
  # log open (as its stdout). Matching by name would also stop the instances of other runs and other worktrees.
  # The stable wrapper lives outside build_dir, so it outlives the run.
  cleanup() {
    if [[ -n "$log" ]]; then
      for pid in $(lsof -t "$log" 2>/dev/null); do
        [[ "$pid" == "$tail_pid" ]] || kill "$pid" 2>/dev/null || true
      done
    fi
    if [[ -n "$tail_pid" ]]; then kill "$tail_pid" 2>/dev/null || true; fi
    rm -rf "$build_dir" ${log:+"$log"} ${errors:+"$errors"}
  }
  trap cleanup TERM INT EXIT
  bin_dir="$(cd "$(dirname "$bin")" && pwd)"
  mkdir -p "$app/Contents/MacOS"
  cp "$bin" "$app/Contents/MacOS/dito"
  # Liquid Glass icon, same pipeline as bundle.sh (cached; see docs/IMPLEMENTATION.md, Engineering Traps).
  # With CFBundleIconName present the system draws the icon from Assets.car in every
  # appearance, and system.rs::set_app_icon keeps out of the way.
  "$(dirname "$0")/icon.sh" compile-cached "$app/Contents/Resources"
  # shellcheck source=scripts/permission-strings.sh
  source "$(dirname "$0")/permission-strings.sh"
  write_permission_strings "$app/Contents/Resources"
  cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>ja</string>
  <key>CFBundleName</key><string>Dito Dev</string>
  <key>CFBundleDisplayName</key><string>Dito Dev</string>
  <key>CFBundleIdentifier</key><string>com.fang2hou.dito-dev</string>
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
  bundle_version=$("$(dirname "$0")/workspace-version.sh" --bundle)
  plutil -replace CFBundleVersion -string "$bundle_version" "$app/Contents/Info.plist"
  plutil -replace CFBundleShortVersionString -string "$bundle_version" "$app/Contents/Info.plist"
  # without Assets.car, CFBundleIconName would name a missing icon
  if [[ ! -s "$app/Contents/Resources/Assets.car" ]]; then
    /usr/libexec/PlistBuddy -c "Delete :CFBundleIconName" "$app/Contents/Info.plist"
  fi
  updater_app=""
  if [[ -x "$bin_dir/dito-updater" ]]; then
    # shellcheck source=scripts/updater-app.sh
    source "$(dirname "$0")/updater-app.sh"
    write_updater_app "$app/Contents/Helpers" "$bin_dir/dito-updater" "$bundle_id.updater" \
      "$app/Contents/Resources" "$bundle_version"
    updater_app="$app/Contents/Helpers/$UPDATER_APP_NAME"
  fi
  if [[ -n "$signing_sha1" ]]; then
    if [[ -n "$updater_app" ]]; then
      codesign --force --sign "$signing_sha1" "$updater_app"
    fi
    codesign --force --identifier "$bundle_id" --sign "$signing_sha1" "$app"
  fi
  if [[ -n "$stable_app" ]]; then
    ensure_stable_app_replaceable
    rm -rf "$stable_app"
    mv "$app" "$stable_app"
    app=$stable_app
  fi
  if [[ -n "$signing_sha1" ]]; then
    echo "dev-signing: $app signed with \"$signing_name\" (SHA-1 $signing_sha1)" >&2
  fi

  log="$(mktemp -t dito-dev)"
  # A file of its own: two descriptors on one file would write over each other. Panics arrive here.
  errors="$(mktemp -t dito-dev-stderr)"
  tail -q -F "$log" "$errors" 2>/dev/null &
  tail_pid=$!
  # LaunchServices starts the app with a clean environment, so the log filter is handed over explicitly.
  env_args=()
  if [[ -n "${RUST_LOG:-}" ]]; then env_args=(--env "RUST_LOG=$RUST_LOG"); fi
  # The wrapper has no film files of its own: the app plays them from the checkout.
  env_args+=(--env "DITO_INTRO_DIR=$checkout/assets/intro" --env "DITO_DEV_BIN_DIR=$bin_dir")
  if [[ -n "${DITO_INTRO:-}" ]]; then env_args+=(--env "DITO_INTRO=$DITO_INTRO"); fi
  open -W -n "$app" --stdout "$log" --stderr "$errors" ${env_args[@]+"${env_args[@]}"} --args "$@"
  rc=$?
  cleanup
  trap - EXIT
  exit "$rc"
fi

if [[ -n "$signing_sha1" ]]; then
  # Stable identifier + stable cert = stable designated requirement = stable TCC entry.
  codesign --force --identifier "$bundle_id" --sign "$signing_sha1" "$bin"
fi

exec "$bin" "$@"
