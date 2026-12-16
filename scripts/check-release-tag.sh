#!/usr/bin/env bash
# Verify a release tag that was pushed by hand before building it: it must follow the channel
# rules in scripts/release-version.sh and point at a commit on main. Needs full history and tags.
#
# Usage: TAG=v1.0.0 scripts/check-release-tag.sh
set -euo pipefail
cd "$(dirname "$0")/.."

exec scripts/release-version.sh check "${TAG:?set TAG to the release tag}"
