#!/usr/bin/env bash
# All checks before reporting, with short output: one line per step, details only on failure.
#
#   script/check.sh                          fmt, build, clippy (Linux + Windows), tests, i18n, licences, audit
#   script/check.sh --mariadb                plus the MySQL/MariaDB tests (script/test-mariadb.sh test)
#   script/check.sh --mssql                  plus the SQL Server tests (script/test-mssql.sh test, Podman)
#   script/check.sh --ssh                    plus the tunnel test against OpenSSH (script/test-ssh.sh test, Podman)
#   script/check.sh --shots "design value"   plus screenshots of these scenes (light, German)
#   script/check.sh --quick                  without the Windows clippy and cargo audit
#
# Exit code 0 = everything passed. Afterwards the Windows target is removed (disk space).
set -uo pipefail
cd "$(dirname "$0")/.."
# shellcheck disable=SC1091
source "$HOME/.cargo/env" 2>/dev/null || true

mariadb=0
mssql=0
ssh=0
quick=0
shots=""
while [ $# -gt 0 ]; do
  case "$1" in
    --mariadb) mariadb=1 ;;
    --mssql) mssql=1 ;;
    --ssh) ssh=1 ;;
    --quick) quick=1 ;;
    --shots) shift; shots="${1:-}" ;;
    *) echo "unknown option: $1"; exit 2 ;;
  esac
  shift
done

fail=0
log=$(mktemp)
trap 'rm -f "$log"' EXIT

# step NAME COMMAND...: "ok NAME" or "FAIL NAME" plus the lines that explain it.
step() {
  local name=$1
  shift
  if "$@" >"$log" 2>&1; then
    printf 'ok    %s%s\n' "$name" "$(summary "$name")"
  else
    printf 'FAIL  %s\n' "$name"
    local why
    why=$(grep -E '^(error|warning)(\[|:)|^ +--> |panicked at|^test .* FAILED|assertion|left:|right:|^Error' "$log" | head -30)
    if [ -n "$why" ]; then echo "$why"; else tail -20 "$log"; fi
    fail=1
  fi
}

# Extra facts for a passing step (test counts, screenshots).
summary() {
  case "$1" in
    test*|mariadb*|mssql*|ssh*)
      awk '/^test result:/ {p += $4; f += $6} END {if (p + f > 0) printf " (%d passed)", p}' "$log" ;;
    screenshots)
      printf ' (%s)' "$(grep -c '^screenshot:' "$log")" ;;
  esac
}

missing_i18n() {
  local out
  out=$(python3 script/i18n-keys.py --missing)
  [ -z "$out" ] || { echo "missing translations:"; echo "$out"; return 1; }
}

step fmt cargo fmt --all --check
step build cargo build --workspace
step clippy cargo clippy --workspace --all-targets -- -D warnings
# macOS: these two need extra tools; say so instead of failing when they are missing.
# (brew install mingw-w64 && rustup target add x86_64-pc-windows-gnu; cargo install cargo-audit)
if [ "$quick" -eq 0 ]; then
  if [ "$(uname -s)" = Darwin ] && ! command -v x86_64-w64-mingw32-gcc >/dev/null; then
    echo "SKIP  clippy-windows (mingw-w64 is missing)"
  else
    step clippy-windows cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
  fi
fi
step test cargo test --workspace
step i18n missing_i18n
step licences python3 script/licenses.py
if [ "$quick" -eq 0 ]; then
  if [ "$(uname -s)" = Darwin ] && ! cargo audit --version >/dev/null 2>&1; then
    echo "SKIP  audit (cargo-audit is not installed)"
  else
    step audit cargo audit
  fi
fi
if [ "$mariadb" -eq 1 ]; then
  step mariadb script/test-mariadb.sh test
fi
if [ "$mssql" -eq 1 ]; then
  step mssql script/test-mssql.sh test
fi
if [ "$ssh" -eq 1 ]; then
  step ssh script/test-ssh.sh test
fi
if [ -n "$shots" ]; then
  step screenshots env SCENES="$shots" THEMES=light LANG_UI=de script/screenshots.sh
  grep '^screenshot:' "$log" | sed 's/^screenshot: /      /'
fi

rm -rf target/x86_64-pc-windows-gnu
size=$(du -sh target 2>/dev/null | cut -f1)
echo "target: ${size:-?} (limit 5G)"
if [ "$fail" -eq 0 ]; then echo "ALL OK"; else echo "FAILED"; fi
exit "$fail"
