#!/usr/bin/env bash
# SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
# SPDX-FileCopyrightText: 2026 Chromaticity
#
# Regenerate the program-compositor golden frames (milestone 4c-1): bundle
# cases.ts (Mix's own Canvas2D drawing and keying) and run it in a
# WKWebView. macOS only. Usage: bash scripts/golden/program-compositor/run.sh
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
out="$root/engine/render/tests/fixtures/program_compositor"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
"$root/node_modules/.bin/esbuild" "$here/cases.ts" --bundle --format=iife \
  --target=safari16 --outfile="$tmp/bundle.js" --log-level=warning
mkdir -p "$tmp/out"
# The Command Line Tools ship a duplicate SwiftBridging module map that
# breaks every Swift build without full Xcode; hide the duplicate with a
# VFS overlay (harmless when Xcode is in use).
cltools_map=/Library/Developer/CommandLineTools/usr/include/swift/bridging.modulemap
overlay=()
if [ -f "$cltools_map" ]; then
  : > "$tmp/empty.modulemap"
  printf '{"version":0,"case-sensitive":"false","roots":[{"type":"file","name":"%s","external-contents":"%s"}]}' \
    "$cltools_map" "$tmp/empty.modulemap" > "$tmp/overlay.yaml"
  overlay=(-vfsoverlay "$tmp/overlay.yaml" -Xcc -ivfsoverlay -Xcc "$tmp/overlay.yaml")
fi
swiftc -O "${overlay[@]}" "$here/capture.swift" -o "$tmp/capture"
"$tmp/capture" "$tmp/bundle.js" "$tmp/out"
# Replace the fixtures only once the capture has succeeded.
rm -rf "$out"
mkdir -p "$(dirname "$out")"
mv "$tmp/out" "$out"
# Match the repo's formatting hooks.
"$root/node_modules/.bin/prettier" --log-level warn --write "$out"/*.json
echo "fixtures in $out"
