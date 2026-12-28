#!/usr/bin/env bash
# Build release binaries and pack dist/dbcraft-<version>-linux-<arch>.tar.gz
# (binaries, icon, .desktop file, licences, README).
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
arch=$(uname -m)
cargo build --release --locked -p dbcraft -p dbcraft-cli
name="dbcraft-${version}-linux-${arch}"
out="dist/${name}"
rm -rf "$out" && mkdir -p "$out"
cp target/release/dbcraft target/release/dbcraft-cli "$out/"
target/release/dbcraft --write-icon "$out/dbcraft.png"
cp packaging/linux/dbcraft.desktop LICENSE-MIT LICENSE-APACHE README.md docs/MCP.md docs/CONTROL.md "$out/"
script/third-party-licenses.py "$out/THIRD-PARTY-LICENSES.txt"
cat > "$out/install.sh" <<'INSTALL'
#!/usr/bin/env bash
# Install for the current user (no root needed).
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons/hicolor/512x512/apps
install -m755 dbcraft dbcraft-cli ~/.local/bin/
install -m644 dbcraft.png ~/.local/share/icons/hicolor/512x512/apps/dbcraft.png
install -m644 dbcraft.desktop ~/.local/share/applications/dbcraft.desktop
echo "DBCraft installed to ~/.local/bin (make sure it is in your PATH)."
INSTALL
chmod +x "$out/install.sh"
tar -C dist -czf "dist/${name}.tar.gz" "$name"
echo "dist/${name}.tar.gz"
