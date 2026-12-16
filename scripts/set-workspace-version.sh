#!/usr/bin/env bash
# Set the workspace version in Cargo.toml and the workspace entries of Cargo.lock, so a release
# build carries the computed version. CI runs it before building and never commits the result.
#
# Usage: scripts/set-workspace-version.sh <version>
set -euo pipefail
cd "$(dirname "$0")/.."

version=${1:?usage: $0 <version>}
num='(0|[1-9][0-9]*)'
[[ $version =~ ^$num\.$num\.$num(-[0-9A-Za-z.-]+)?$ ]] || {
  echo "error: $version is not a SemVer version without build metadata" >&2
  exit 1
}

sed -i.bak "/^\[workspace.package\]/,/^\[/s/^version = \".*\"$/version = \"$version\"/" Cargo.toml
rm -f Cargo.toml.bak
[[ $(scripts/workspace-version.sh) == "$version" ]] || {
  echo "error: could not set the workspace version in Cargo.toml" >&2
  exit 1
}

# Offline reuses the local registry cache; a fresh runner without one resolves online.
cargo update --workspace --offline --quiet 2> /dev/null || cargo update --workspace --quiet
echo "workspace version set to $version"
