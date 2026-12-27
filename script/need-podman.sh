#!/usr/bin/env bash
# Is Podman ready to run a container? Otherwise say what to do and fail.
# macOS: containers run in a small Linux VM, set up once and started after each reboot:
#   brew install podman                 # Apple silicon
#   Intel: Podman 6 and Homebrew dropped it; install podman-installer-macos-amd64.pkg of the
#   latest 5.8.x from https://github.com/podman-container-tools/podman/releases
#   podman machine init --memory 4096   # SQL Server needs about 2 GB
#   podman machine start                # "podman machine stop" frees the memory again
set -euo pipefail
PATH="$PATH:/opt/podman/bin" # the macOS installer's folder, not in every shell's PATH
exec 1>&2 # callers hide stdout; the hint must be seen
if ! command -v podman >/dev/null; then
  if [ "$(uname -s)" = Darwin ]; then echo "Podman is missing: see the comment in script/need-podman.sh"
  else echo "Podman is missing: sudo apt install -y podman"; fi
  exit 1
fi
if ! podman info >/dev/null 2>&1; then
  if [ "$(uname -s)" = Darwin ]; then
    echo "The Podman VM is not running: podman machine start (first time: podman machine init --memory 4096)"
  else
    echo "Podman does not work: see 'podman info'"
  fi
  exit 1
fi
