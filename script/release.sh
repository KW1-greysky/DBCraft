#!/usr/bin/env bash
# For the owner only, on the owner's Mac: sign the update information of a draft release and
# publish it.   script/release.sh vX.Y.Z
# It checks the files the release workflow built (attestation, hashes), writes update.json,
# has you sign it with Touch ID, checks the signature the way the app does and asks before
# publishing. Agents do not run this script.
# With the replacement key: DBCRAFT_SIGN_KEY=/path/to/dbcraft-spare script/release.sh vX.Y.Z
set -euo pipefail
cd "$(dirname "$0")/.."
repo=KW1-greysky/DBCraft
tag=${1:-}
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "usage: $0 vX.Y.Z" >&2; exit 2; }
version=${tag#v}
key=${DBCRAFT_SIGN_KEY:-$HOME/.dbcraft-release/id_ecdsa_sk_rk}
fail() { echo "error: $*" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || fail "this script needs macOS"
[ -f "$key" ] || fail "no signing key at $key"
# This script and the check of the signature run from this folder: it must be exactly main.
git fetch -q origin main "refs/tags/$tag:refs/tags/$tag"
[ -z "$(git status --porcelain)" ] || fail "there are uncommitted or untracked files (git status)"
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || fail "check out the current main first"
commit=$(git rev-parse "$tag^{commit}")
# The attestation only says "built from this tag", not that you wanted this commit.
git merge-base --is-ancestor "$commit" origin/main || fail "$tag is not on main"

last=$(gh release view -R "$repo" --json tagName -q .tagName)
[ "$last" != "$tag" ] && [ "$(printf '%s\n%s\n' "$last" "$tag" | sort -V | tail -1)" = "$tag" ] \
  || fail "$tag is not newer than the published $last"
git fetch -q origin "refs/tags/$last:refs/tags/$last"
echo "Changes since $last:"
git --no-pager log --oneline "$last..$commit"
echo "Of these, in the updater, the scripts and the workflows:"
git --no-pager diff --stat "$last" "$commit" -- crates/update script .github

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/files"
gh release view "$tag" -R "$repo" --json isDraft,isPrerelease,body,assets >"$work/release.json"
gh release download "$tag" -R "$repo" -D "$work/files" \
  -p "dbcraft-$version-macos-universal.tar.gz" -p "dbcraft-$version-macos-universal.dmg" \
  -p "dbcraft-$version-linux-x86_64.tar.gz" -p "dbcraft-$version-windows-x86_64.zip"

# Built by our release workflow from exactly this tag and commit?
for f in "$work"/files/*; do
  gh attestation verify "$f" --repo "$repo" \
    --signer-workflow "$repo/.github/workflows/release.yml" \
    --source-ref "refs/tags/$tag" --source-digest "$commit" \
    --deny-self-hosted-runners >/dev/null || fail "no valid attestation for ${f##*/}"
done

python3 -I - "$version" "$work" <<'PY'
import datetime, hashlib, json, pathlib, sys, unicodedata
version, work = sys.argv[1], pathlib.Path(sys.argv[2])
def fail(text):
    sys.exit(f"error: {text}")
release = json.loads((work / "release.json").read_bytes())
if not release["isDraft"] or release["isPrerelease"]:
    fail("the release must be a draft and not a pre-release")
notes = release["body"].replace("\r\n", "\n").strip()
if not notes:
    fail("write the release text (English) into the draft first")
# Control and direction characters could make the display differ from what gets signed.
if any(unicodedata.category(c) in ("Cc", "Cf") and c not in "\n\t" for c in notes):
    fail("the release text contains invisible characters")
# Limits of the app (crates/update).
if len(notes.encode()) > 32 * 1024:
    fail("the release text is too long for the app")
listed = {a["name"]: a for a in release["assets"]}
names = [f"dbcraft-{version}-{p}" for p in (
    "macos-universal.tar.gz", "macos-universal.dmg", "linux-x86_64.tar.gz", "windows-x86_64.zip")]
files = {}
for name in names:
    path = work / "files" / name
    if not path.is_file():
        fail(f"the draft has no {name}")
    data = path.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if listed[name].get("digest") != f"sha256:{digest}":
        fail(f"{name} differs from what GitHub lists")
    print(f"  {digest}  {name}")
    files[name] = {"name": name, "size": len(data), "sha256": digest}
manifest = {
    "format": 1,
    "app": "dbcraft",
    "version": version,
    "date": datetime.date.today().isoformat(),
    "notes": notes,
    # The app installs from "macos-universal"; the others are listed so that a file swapped
    # later can be told from the signed one.
    "files": dict(zip(("macos-universal", "macos-dmg", "linux-x86_64", "windows-x86_64"),
                      (files[n] for n in names))),
}
text = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
if len(text.encode()) > 64 * 1024:
    fail("update.json is too large for the app")
(work / "update.json").write_bytes(text.encode())
PY

# Read once: what is shown is what gets signed, whatever happens to the file meanwhile.
manifest=$(cat "$work/update.json")
echo
echo "----- update.json ($tag, commit $commit) -----"
printf '%s\n' "$manifest"
echo "----------------------------------------------"
read -r -p "Sign exactly this? [y/N] " answer
[ "$answer" = y ] || fail "not signed"

rm "$work/update.json"
# Apple's ssh-keygen with the Secure Enclave: Touch ID. An ordinary key file asks for its password.
case "$key" in
  *_sk_rk) export SSH_SK_PROVIDER=/usr/lib/ssh-keychain.dylib ;;
esac
printf '%s\n' "$manifest" | /usr/bin/ssh-keygen -Y sign -f "$key" -n dbcraft-update >"$work/update.json.sig"
printf '%s\n' "$manifest" >"$work/update.json"
# Never skip this: a cancelled Touch ID still exits with 0 and leaves an invalid signature.
export PATH="$HOME/.cargo/bin:$PATH"
cargo run -q --locked -p dbcraft-update --example check -- "$work/update.json" "$work/update.json.sig" \
  || fail "the app would not accept this signature (cancelled?). Nothing was uploaded."

read -r -p "Attach the signature and PUBLISH $tag now? [y/N] " answer
[ "$answer" = y ] || fail "not published"
# Still a draft with the files that were signed?
gh release view "$tag" -R "$repo" --json isDraft,assets >"$work/now.json"
python3 -I - "$work" <<'PY'
import json, pathlib, sys
work = pathlib.Path(sys.argv[1])
now = json.loads((work / "now.json").read_bytes())
listed = {a["name"]: a.get("digest") for a in now["assets"]}
signed = json.loads((work / "update.json").read_bytes())["files"].values()
if not now["isDraft"] or any(listed.get(f["name"]) != "sha256:" + f["sha256"] for f in signed):
    sys.exit("error: the draft has changed since it was checked")
PY
gh release upload "$tag" "$work/update.json" "$work/update.json.sig" -R "$repo" --clobber
gh release edit "$tag" -R "$repo" --draft=false --latest
echo "published: https://github.com/$repo/releases/tag/$tag"
