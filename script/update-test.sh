#!/usr/bin/env bash
# macOS: build an app that updates from this computer, to try the whole way.
#   A (current version) updates to B; C is a newer one that fails right after the update.
# Writes everything to target/update-test/<time>. Uses a throwaway key and its own config
# folder (~/dbcraft-test/config), so your connections and passwords are not touched.
#   script/update-test.sh
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
git diff --quiet -- Cargo.toml Cargo.lock || { echo "Commit Cargo.toml and Cargo.lock first." >&2; exit 1; }

root=$PWD
out="$root/target/update-test/$(date +%H%M%S)"
serve="$out/serve"
config="$HOME/dbcraft-test/config"
mkdir -p "$serve" "$out/key" "$config"
trap 'git -C "$root" checkout -q -- Cargo.toml Cargo.lock' EXIT

ssh-keygen -q -t ed25519 -N "" -C update-test -f "$out/key/test"
export DBCRAFT_TEST_URL="http://127.0.0.1:8766"
DBCRAFT_TEST_KEY=$(cat "$out/key/test.pub")
export DBCRAFT_TEST_KEY
export DBCRAFT_FEATURES="dbcraft/update-test"
current=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
major_minor=${current%.*}
patch=${current##*.}
arch=$(uname -m)

build() { # label version
  git checkout -q -- Cargo.toml Cargo.lock
  sed -i '' "s/^version = \"$current\"/version = \"$2\"/" Cargo.toml
  cargo update -q --workspace --offline
  script/package-macos.sh --native >"$out/build-$1.log" 2>&1 || { tail -20 "$out/build-$1.log"; exit 1; }
  local name="dbcraft-$2-macos-$arch"
  local app="dist/$name/DBCraft.app"
  plutil -insert LSEnvironment -json "{\"DBCRAFT_CONFIG_DIR\":\"$config\"}" "$app/Contents/Info.plist"
  codesign --force --sign - "$app"
  mkdir -p "$out/$1" "$out/dist-$1"
  cp -R "$app" "$out/$1/DBCraft.app"
  COPYFILE_DISABLE=1 tar -C "$out/$1" -czf "$serve/test-$1.tar.gz" DBCraft.app
  # Out of dist/: these must never be taken for a release.
  mv "dist/$name" "dist/$name.dmg" "dist/$name.tar.gz" "$out/dist-$1/"
}

manifest() { # label version file
  python3 -I - "$2" "$serve/test-$1.tar.gz" "$serve/$3" <<'PY'
import hashlib, json, os, sys
version, archive, target = sys.argv[1:]
data = open(archive, "rb").read()
json.dump({"format": 1, "app": "dbcraft", "version": version, "date": "2026-01-31",
           "notes": f"Test release {version}. Nothing here is published.",
           "files": {"macos-universal": {"name": os.path.basename(archive), "size": len(data),
                                          "sha256": hashlib.sha256(data).hexdigest()}}},
          open(target, "w"))
PY
  ssh-keygen -q -Y sign -f "$out/key/test" -n dbcraft-update "$serve/$3"
}

build a "$current"
# A comes as a disk image, like a real download.
mkdir -p "$out/dmg"
cp -R "$out/a/DBCraft.app" "$out/dmg/DBCraft.app"
ln -s /Applications "$out/dmg/Applications"
hdiutil create -quiet -volname "DBCraft Test" -srcfolder "$out/dmg" -format UDZO "$serve/DBCraft-Test.dmg"

b="$major_minor.$((patch + 1))"
c="$major_minor.$((patch + 2))"
build b "$b"
DBCRAFT_TEST_CRASH=1 build c "$c"
manifest b "$b" update.json
manifest c "$c" update-broken.json
echo "$serve"
