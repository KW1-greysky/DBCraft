#!/usr/bin/env bash
# Throwaway MariaDB for the driver tests. With the server installed it runs as the current user
# (no sudo); without it (macOS: Homebrew has no Intel build any more) in a Podman container.
#
#   script/test-mariadb.sh start   # prints the export line for the tests
#   script/test-mariadb.sh stop    # stops the server and deletes its data
#   script/test-mariadb.sh test    # start, run the MySQL tests, stop
#
# Needs the MariaDB server (mariadbd, mariadb-install-db; macOS: brew install mariadb). Data lives in
# $DBCRAFT_MARIADB_DIR (default /tmp/dbcraft-mariadb), port $DBCRAFT_MARIADB_PORT (33306).
# Container: image $DBCRAFT_MARIADB_IMAGE (mariadb:11.4), port only on 127.0.0.1.
set -euo pipefail
PATH="$PATH:/opt/podman/bin" # the macOS installer's folder, not in every shell's PATH
cd "$(dirname "$0")/.."
DIR=${DBCRAFT_MARIADB_DIR:-/tmp/dbcraft-mariadb}
PORT=${DBCRAFT_MARIADB_PORT:-33306}
SOCK="$DIR/mysqld.sock"
URL="mysql://dbcraft:dbcraft-test-pw@127.0.0.1:$PORT/dbcraft_test"

NAME=dbcraft-mariadb
IMAGE=${DBCRAFT_MARIADB_IMAGE:-docker.io/library/mariadb:11.4}
if command -v mariadbd >/dev/null; then
  CONTAINER=0
  FROM=127.0.0.1 # where the tests' user connects from
  client() { mariadb --no-defaults --socket="$SOCK" -u "$(id -un)" "$@"; }
  running() { [ -S "$SOCK" ]; }
else
  CONTAINER=1
  FROM=% # connections arrive through Podman's port forwarding
  client() { podman exec -i "$NAME" mariadb -u root "$@"; }
  running() { [ "$(podman inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null || true)" = "true" ]; }
fi

start_server() {
  rm -rf "$DIR"; mkdir -p "$DIR"
  mariadb-install-db --no-defaults --user="$(id -un)" --datadir="$DIR/data" \
    --auth-root-authentication-method=socket --skip-test-db >"$DIR/install.log" 2>&1
  mariadbd --no-defaults --datadir="$DIR/data" --socket="$SOCK" --port="$PORT" \
    --bind-address=127.0.0.1 --pid-file="$DIR/mysqld.pid" --log-error="$DIR/error.log" \
    --skip-name-resolve >/dev/null 2>&1 &
  for _ in $(seq 1 100); do [ -S "$SOCK" ] && break; sleep 0.1; done
  [ -S "$SOCK" ] || { echo "MariaDB did not start:"; tail -20 "$DIR/error.log"; exit 1; }
}

start_container() {
  script/need-podman.sh
  podman rm -f -v "$NAME" >/dev/null 2>&1 || true
  # Root without password, reachable only from inside the container.
  podman run -d --name "$NAME" -e MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=1 -e MARIADB_ROOT_HOST=localhost \
    -p "127.0.0.1:$PORT:3306" "$IMAGE" --skip-name-resolve >/dev/null
  ready() { podman exec "$NAME" healthcheck.sh --connect --innodb_initialized >/dev/null 2>&1; }
  for _ in $(seq 1 120); do ready && break; sleep 1; done
  ready || { echo "MariaDB did not start:"; podman logs --tail 30 "$NAME"; exit 1; }
}

start() {
  if running; then echo "already running"; echo "export DBCRAFT_TEST_MYSQL=$URL"; return; fi
  if [ "$CONTAINER" = 1 ]; then start_container; else start_server; fi
  client <<SQL
CREATE DATABASE dbcraft_test CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
CREATE DATABASE dbcraft_other;
CREATE USER 'dbcraft'@'$FROM' IDENTIFIED BY 'dbcraft-test-pw';
GRANT ALL ON dbcraft_test.* TO 'dbcraft'@'$FROM';
GRANT SELECT ON dbcraft_other.* TO 'dbcraft'@'$FROM';
GRANT ALL ON dbcraft_scratch.* TO 'dbcraft'@'$FROM';
GRANT ALL ON \`dbcraft\_dump%\`.* TO 'dbcraft'@'$FROM';
SQL
  client <<'SQL'
USE dbcraft_test;
CREATE TABLE customers (
  id INT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
  email VARCHAR(255) NOT NULL,
  name VARCHAR(100) NOT NULL COMMENT 'Display name',
  balance DECIMAL(12,2) NOT NULL DEFAULT 0.00,
  created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
  note TEXT NULL,
  UNIQUE KEY uq_customers_email (email)
) COMMENT='Test customers';
CREATE TABLE orders (
  id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
  customer_id INT UNSIGNED NOT NULL,
  status ENUM('new','paid','shipped') NOT NULL DEFAULT 'new',
  total DECIMAL(10,2) NOT NULL,
  big BIGINT UNSIGNED NULL,
  shipped DATE NULL,
  KEY ix_orders_customer (customer_id),
  CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id) ON DELETE RESTRICT
);
CREATE TABLE blobs (id INT PRIMARY KEY, data MEDIUMBLOB NULL, flag BIT(1) NULL, t TIME NULL, j JSON NULL);
CREATE TABLE log_no_key (at DATETIME NOT NULL, msg VARCHAR(200) NOT NULL);
CREATE VIEW v_paid AS SELECT id, total FROM orders WHERE status = 'paid';
CREATE FUNCTION add_tax(x DECIMAL(10,2)) RETURNS DECIMAL(10,2) DETERMINISTIC RETURN x * 1.19;
CREATE PROCEDURE noop() SELECT 1;
CREATE TRIGGER trg_orders_bi BEFORE INSERT ON orders FOR EACH ROW SET NEW.total = ROUND(NEW.total, 2);
INSERT INTO customers (email, name, balance, created_at, note) VALUES
  ('anna@example.org', 'Anna Müller', 12.50, '2026-12-01 10:00:00', NULL),
  ('ben@example.org', 'Ben Yılmaz', 0.00, '2026-12-02 11:30:00', 'Grüße, „Zitat“ & ''Apostroph'''),
  ('clara@example.org', 'Clara 日本', 99999999.99, '2026-12-03 12:45:59', '');
INSERT INTO orders (customer_id, status, total, big, shipped) VALUES
  (1, 'paid', 19.90, 18446744073709551615, '2026-12-05'),
  (1, 'new', 5.00, NULL, NULL),
  (2, 'shipped', 120.00, 42, '2026-12-06'),
  (3, 'paid', 0.10, 0, NULL);
INSERT INTO blobs VALUES (1, UNHEX('89504E470D0A1A0A'), b'1', '-01:30:15', '{"a": [1, 2]}'), (2, NULL, NULL, NULL, NULL);
INSERT INTO log_no_key VALUES ('2026-12-01 00:00:00', 'start');
-- Many rows for limits and cancelling.
CREATE TABLE numbers (n INT NOT NULL PRIMARY KEY);
INSERT INTO numbers SELECT seq FROM seq_1_to_200000;
SQL
  echo "export DBCRAFT_TEST_MYSQL=$URL"
}

stop() {
  if [ "$CONTAINER" = 1 ]; then podman rm -f -v "$NAME" >/dev/null 2>&1 || true; return; fi
  # Wait for the process itself: it still writes files after the socket is gone.
  if [ -f "$DIR/mysqld.pid" ]; then
    pid=$(cat "$DIR/mysqld.pid")
    kill "$pid" 2>/dev/null || true
    for _ in $(seq 1 300); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
  fi
  rm -rf "$DIR"
}

case "${1:-}" in
  start) start ;;
  stop) stop ;;
  test)
    # A server that was already running (e.g. started for trying the app) stays running;
    # only a server started here is stopped again.
    if running; then
      echo "using the running test server (it keeps running)"
      # Servers started before a grant was added get it now (idempotent).
      client -e "GRANT ALL ON dbcraft_scratch.* TO 'dbcraft'@'$FROM'"
      client -e "GRANT ALL ON \`dbcraft\\_dump%\`.* TO 'dbcraft'@'$FROM'"
    else
      start >/dev/null
      trap stop EXIT
    fi
    DBCRAFT_TEST_MYSQL=$URL cargo test --workspace mysql -- --test-threads=4
    ;;
  *) echo "usage: $0 start|stop|test"; exit 2 ;;
esac
