#!/usr/bin/env bash
# Build release binaries and pack dist/dbcraft-<version>-windows-x86_64.zip. Runs on Windows
# (Git Bash, as in the release workflow); needs 7-Zip.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
cargo build --release --locked -p dbcraft -p dbcraft-cli
name="dbcraft-${version}-windows-x86_64"
out="dist/${name}"
rm -rf "$out" "dist/${name}.zip" && mkdir -p "$out"
cp target/release/dbcraft.exe target/release/dbcraft-cli.exe "$out/"
cp LICENSE-MIT LICENSE-APACHE README.md docs/MCP.md docs/CONTROL.md "$out/"
(cd dist && 7z a -bd "${name}.zip" "$name" >/dev/null)
echo "dist/${name}.zip"
