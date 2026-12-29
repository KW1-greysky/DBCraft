#!/usr/bin/env bash
# Build DBCraft.app, universal (Intel + Apple Silicon), and pack
# dist/dbcraft-<version>-macos-universal.dmg. Runs on macOS only.
# With --native only for this Mac's processor (much faster, for local testing).
# Also writes dist/…tar.gz with just the app: the file the updater installs.
# DBCRAFT_FEATURES adds cargo features (script/update-test.sh).
# Needs: rustup target add x86_64-apple-darwin aarch64-apple-darwin
# The app is signed ad hoc, not notarized: downloaded copies must be allowed by the user in
# System Settings > Privacy & Security.
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(uname -s)" = Darwin ] || { echo "This script needs macOS." >&2; exit 1; }

version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
export MACOSX_DEPLOYMENT_TARGET=11.0
# Only this packaged app may replace itself with an update.
export DBCRAFT_SELF_UPDATE=1
case "${1:-}" in
  "") arch=universal; targets=(x86_64-apple-darwin aarch64-apple-darwin) ;;
  --native)
    arch=$(uname -m)
    if [ "$arch" = arm64 ]; then targets=(aarch64-apple-darwin); else targets=(x86_64-apple-darwin); fi ;;
  *) echo "usage: $0 [--native]" >&2; exit 2 ;;
esac
target_args=()
for t in "${targets[@]}"; do target_args+=(--target "$t"); done

# One cargo call for both targets: they share the job slots instead of competing for the CPU.
cargo build --release --locked -p dbcraft -p dbcraft-cli "${target_args[@]}" \
  ${DBCRAFT_FEATURES:+--features "$DBCRAFT_FEATURES"}

name="dbcraft-${version}-macos-${arch}"
out="dist/${name}"
app="${out}/DBCraft.app"
rm -rf "$out" "dist/${name}.dmg" "dist/${name}.tar.gz"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

for bin in dbcraft dbcraft-cli; do
  inputs=()
  for t in "${targets[@]}"; do inputs+=("target/$t/release/$bin"); done
  lipo -create -output "$app/Contents/MacOS/$bin" "${inputs[@]}"
done

# The icon is drawn by the app itself; scale it down to the sizes macOS wants.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
iconset="$tmp/DBCraft.iconset"
mkdir "$iconset"
"$app/Contents/MacOS/dbcraft" --write-icon "$tmp/icon.png"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$tmp/icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
done
for size in 16 32 128 256; do
  sips -z $((size * 2)) $((size * 2)) "$tmp/icon.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/DBCraft.icns"

sed "s/@VERSION@/${version}/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
cp LICENSE-MIT LICENSE-APACHE "$app/Contents/Resources/"
script/third-party-licenses.py "$app/Contents/Resources/THIRD-PARTY-LICENSES.txt"

codesign --force --sign - "$app/Contents/MacOS/dbcraft-cli"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
COPYFILE_DISABLE=1 tar -C "$out" -czf "dist/${name}.tar.gz" DBCraft.app

cp LICENSE-MIT LICENSE-APACHE README.md docs/MCP.md docs/CONTROL.md "$out/"
cp "$app/Contents/Resources/THIRD-PARTY-LICENSES.txt" "$out/"
ln -s /Applications "$out/Applications"
hdiutil create -quiet -volname "DBCraft ${version}" -srcfolder "$out" -format UDZO "dist/${name}.dmg"
echo "dist/${name}.dmg"
echo "dist/${name}.tar.gz"
