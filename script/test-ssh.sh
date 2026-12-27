#!/usr/bin/env bash
# Throwaway OpenSSH server for the SSH tunnel test against a real sshd, in a rootless Podman
# container (Alpine + openssh, about 10 MB). It forwards to the test MariaDB.
#
#   script/test-ssh.sh start   # prints the export line for the test
#   script/test-ssh.sh stop    # removes the container
#   script/test-ssh.sh test    # start sshd and MariaDB, run the test, stop both
#
# Linux: host network, sshd listens only on 127.0.0.1:$DBCRAFT_SSH_PORT (2222).
# macOS: the container runs in the Podman VM. The port is published on 127.0.0.1 only, and sshd
# reaches the Mac's MariaDB as host.containers.internal.
# Login tunnel / Tunnel-Pw1 (test only). The tunnel tests against the in-process SSH server
# run in every `cargo test` anyway; this one checks interplay with OpenSSH.
set -euo pipefail
PATH="$PATH:/opt/podman/bin" # the macOS installer's folder, not in every shell's PATH
cd "$(dirname "$0")/.."
NAME=dbcraft-sshd
IMAGE=${DBCRAFT_SSH_IMAGE:-docker.io/library/alpine:3}
PORT=${DBCRAFT_SSH_PORT:-2222}
URL="tunnel:Tunnel-Pw1@127.0.0.1:$PORT"

running() { [ "$(podman inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null || true)" = "true" ]; }
mac() { [ "$(uname -s)" = Darwin ]; }
if mac; then
  NET=(-p "127.0.0.1:$PORT:$PORT"); LISTEN=0.0.0.0
else
  NET=(--network host); LISTEN=127.0.0.1
fi

# The greeting, not just an open port: Podman's forwarder accepts before sshd runs.
listening() {
  ( exec 3<>"/dev/tcp/127.0.0.1/$PORT" && read -r -t 2 line <&3 && [[ $line == SSH-* ]] ) 2>/dev/null
}

start() {
  script/need-podman.sh
  if running && listening; then echo "export DBCRAFT_TEST_SSH=$URL"; return; fi
  podman rm -f "$NAME" >/dev/null 2>&1 || true
  podman run -d --name "$NAME" "${NET[@]}" "$IMAGE" sh -c \
    "apk add --no-cache openssh >/dev/null && ssh-keygen -A >/dev/null && adduser -D tunnel \
     && echo tunnel:Tunnel-Pw1 | chpasswd && exec /usr/sbin/sshd -D -e -p $PORT \
        -o ListenAddress=$LISTEN -o PasswordAuthentication=yes -o AllowTcpForwarding=yes" >/dev/null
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
    # The database address as the SSH server sees it.
    if mac; then mysql=${mysql/@127.0.0.1:/@host.containers.internal:}; fi
    source "$HOME/.cargo/env" 2>/dev/null || true
    DBCRAFT_TEST_SSH=$URL DBCRAFT_TEST_MYSQL=$mysql cargo test -p dbcraft-driver real_openssh
    ;;
  *) echo "usage: $0 start|stop|test"; exit 2 ;;
esac
