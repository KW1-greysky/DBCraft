#!/usr/bin/env bash
# Throwaway OpenSSH server for the SSH tunnel test against a real sshd, in a rootless Podman
# container (Alpine + openssh, about 10 MB). It forwards to the test MariaDB.
#
#   script/test-ssh.sh start   # prints the export line for the test
#   script/test-ssh.sh stop    # removes the container
#   script/test-ssh.sh test    # start sshd and MariaDB, run the test, stop both
#
# Host network, but sshd listens only on 127.0.0.1:$DBCRAFT_SSH_PORT (2222).
# Login tunnel / Tunnel-Pw1 (test only). The tunnel tests against the in-process SSH server
# run in every `cargo test` anyway; this one checks interplay with OpenSSH.
set -euo pipefail
cd "$(dirname "$0")/.."
NAME=dbcraft-sshd
IMAGE=${DBCRAFT_SSH_IMAGE:-docker.io/library/alpine:3}
PORT=${DBCRAFT_SSH_PORT:-2222}
URL="tunnel:Tunnel-Pw1@127.0.0.1:$PORT"

running() { [ "$(podman inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null || true)" = "true" ]; }
listening() { ss -ltn 2>/dev/null | grep -q "127.0.0.1:$PORT "; }

start() {
  command -v podman >/dev/null || { echo "Podman is missing: sudo apt install -y podman"; exit 1; }
  if running && listening; then echo "export DBCRAFT_TEST_SSH=$URL"; return; fi
  podman rm -f "$NAME" >/dev/null 2>&1 || true
  podman run -d --name "$NAME" --network host "$IMAGE" sh -c \
    "apk add --no-cache openssh >/dev/null && ssh-keygen -A >/dev/null && adduser -D tunnel \
     && echo tunnel:Tunnel-Pw1 | chpasswd && exec /usr/sbin/sshd -D -e -p $PORT \
        -o ListenAddress=127.0.0.1 -o PasswordAuthentication=yes -o AllowTcpForwarding=yes" >/dev/null
  for _ in $(seq 1 60); do listening && break; sleep 1; done
  listening || { echo "sshd did not start:"; podman logs "$NAME" | tail -5; exit 1; }
  echo "export DBCRAFT_TEST_SSH=$URL"
}

stop() { podman rm -f "$NAME" >/dev/null 2>&1 || true; }

case "${1:-}" in
  start) start ;;
  stop) stop ;;
  test)
    start >/dev/null
    mysql=$(script/test-mariadb.sh start | sed -n 's/^export DBCRAFT_TEST_MYSQL=//p')
    trap 'stop; script/test-mariadb.sh stop >/dev/null' EXIT
    source "$HOME/.cargo/env" 2>/dev/null || true
    DBCRAFT_TEST_SSH=$URL DBCRAFT_TEST_MYSQL=$mysql cargo test -p dbcraft-driver real_openssh
    ;;
  *) echo "usage: $0 start|stop|test"; exit 2 ;;
esac
