#!/usr/bin/env bash
# Print the workspace version from Cargo.toml (a release build sets it with set-workspace-version.sh).
# With --bundle, print the Info.plist form instead: the SemVer core without the prerelease
# or build metadata, because CFBundleVersion and CFBundleShortVersionString accept only one
# to three period-separated integers (1.0.0-alpha.1 becomes 1.0.0).
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
if [[ -z $version ]]; then
  echo "error: no workspace version in Cargo.toml" >&2
  exit 1
fi

case "${1:-}" in
  "") ;;
  --bundle)
    version=${version%%[-+]*}
    if [[ ! $version =~ ^[0-9]+(\.[0-9]+){0,2}$ ]]; then
      echo "error: bundle version $version is not one to three period-separated integers" >&2
      exit 1
    fi
    ;;
  *)
    echo "usage: $0 [--bundle]" >&2
    exit 2
    ;;
esac
printf '%s\n' "$version"
