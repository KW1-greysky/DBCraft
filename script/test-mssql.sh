#!/usr/bin/env bash
# Throwaway SQL Server for the driver tests, in a rootless Podman container.
#
#   script/test-mssql.sh start   # prints the export line for the tests
#   script/test-mssql.sh stop    # removes the container and its data
#   script/test-mssql.sh test    # start, run the SQL Server tests, stop
#
# Needs Podman (Linux: sudo apt install podman; macOS: brew install podman, see need-podman.sh). The image (mcr.microsoft.com/mssql/server, about
# 1.5 GB) stays in Podman's store; `podman rmi` removes it. The container needs about 2 GB RAM.
# Starting it accepts the SQL Server EULA (ACCEPT_EULA=Y) for this local test server; the
# Developer edition is free for development and tests.
# Port $DBCRAFT_MSSQL_PORT (14333), only on 127.0.0.1.
set -euo pipefail
PATH="$PATH:/opt/podman/bin" # the macOS installer's folder, not in every shell's PATH
cd "$(dirname "$0")/.."
NAME=dbcraft-mssql
IMAGE=${DBCRAFT_MSSQL_IMAGE:-mcr.microsoft.com/mssql/server:2022-latest}
PORT=${DBCRAFT_MSSQL_PORT:-14333}
SA_PW='DbCraft-sa-Pw1!'
URL="mssql://dbcraft:DbCraft-test-Pw1@127.0.0.1:$PORT/dbcraft_test"

running() { [ "$(podman inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null || true)" = "true" ]; }

# sqlcmd inside the container; -C trusts the server's own certificate, -b stops on errors.
# With an argument it runs that query, else the script on stdin (with GO lines).
sql() {
  local bin=/opt/mssql-tools18/bin/sqlcmd
  if [ $# -gt 0 ]; then
    podman exec "$NAME" "$bin" -C -b -S localhost -U sa -P "$SA_PW" -Q "$1"
  else
    podman exec -i "$NAME" "$bin" -C -b -S localhost -U sa -P "$SA_PW"
  fi
}

start() {
  script/need-podman.sh
  if running; then echo "already running"; echo "export DBCRAFT_TEST_MSSQL=$URL"; return; fi
  podman rm -f "$NAME" >/dev/null 2>&1 || true
  podman run -d --name "$NAME" -e ACCEPT_EULA=Y -e "MSSQL_SA_PASSWORD=$SA_PW" -e MSSQL_PID=Developer \
    -p "127.0.0.1:$PORT:1433" "$IMAGE" >/dev/null
  for _ in $(seq 1 120); do sql "SELECT 1" >/dev/null 2>&1 && break; sleep 1; done
  sql "SELECT 1" >/dev/null 2>&1 || { echo "SQL Server did not start:"; podman logs --tail 30 "$NAME"; exit 1; }
  sql >/dev/null <<'SQL'
CREATE DATABASE dbcraft_test;
CREATE DATABASE dbcraft_other;
GO
CREATE LOGIN dbcraft WITH PASSWORD = 'DbCraft-test-Pw1', CHECK_POLICY = OFF;
-- Creating and dropping databases in the tests (dbcraft_scratch).
ALTER SERVER ROLE dbcreator ADD MEMBER dbcraft;
GO
USE dbcraft_other;
CREATE USER dbcraft FOR LOGIN dbcraft;
ALTER ROLE db_datareader ADD MEMBER dbcraft;
GO
USE dbcraft_test;
CREATE USER dbcraft FOR LOGIN dbcraft;
ALTER ROLE db_owner ADD MEMBER dbcraft;
GO
CREATE SCHEMA sales;
GO
CREATE TABLE dbo.customers (
  id int IDENTITY(1,1) NOT NULL CONSTRAINT pk_customers PRIMARY KEY,
  email nvarchar(255) NOT NULL CONSTRAINT uq_customers_email UNIQUE,
  name nvarchar(100) NOT NULL,
  balance decimal(12,2) NOT NULL CONSTRAINT df_customers_balance DEFAULT (0),
  created_at datetime2(0) NOT NULL CONSTRAINT df_customers_created DEFAULT (sysdatetime()),
  note nvarchar(max) NULL
);
EXEC sp_addextendedproperty N'MS_Description', N'Display name', N'SCHEMA', N'dbo', N'TABLE', N'customers', N'COLUMN', N'name';
CREATE TABLE sales.orders (
  id bigint IDENTITY(1,1) NOT NULL CONSTRAINT pk_orders PRIMARY KEY,
  customer_id int NOT NULL CONSTRAINT fk_orders_customer REFERENCES dbo.customers (id),
  status varchar(10) NOT NULL CONSTRAINT df_orders_status DEFAULT ('new') CONSTRAINT ck_orders_status CHECK (status IN ('new', 'paid', 'shipped')),
  total money NOT NULL,
  shipped date NULL,
  guid uniqueidentifier NOT NULL CONSTRAINT df_orders_guid DEFAULT (newid()),
  at_offset datetimeoffset(3) NULL
);
CREATE INDEX ix_orders_customer ON sales.orders (customer_id);
CREATE TABLE dbo.blobs (id int NOT NULL PRIMARY KEY, data varbinary(max) NULL, flag bit NULL, t time(3) NULL, x xml NULL);
CREATE TABLE dbo.log_no_key (at datetime NOT NULL, msg nvarchar(200) NOT NULL);
GO
CREATE VIEW sales.v_paid AS SELECT id, total FROM sales.orders WHERE status = 'paid';
GO
CREATE FUNCTION dbo.add_tax (@x decimal(10,2)) RETURNS decimal(10,2) AS BEGIN RETURN @x * 1.19; END;
GO
CREATE PROCEDURE dbo.noop AS SELECT 1 AS one;
GO
CREATE TRIGGER sales.trg_orders_ai ON sales.orders AFTER INSERT AS SET NOCOUNT ON;
GO
INSERT INTO dbo.customers (email, name, balance, created_at, note) VALUES
  (N'anna@example.org', N'Anna Müller', 12.50, '2026-12-01 10:00:00', NULL),
  (N'ben@example.org', N'Ben Yılmaz', 0.00, '2026-12-02 11:30:00', N'Grüße, „Zitat“ & ''Apostroph'''),
  (N'clara@example.org', N'Clara 日本', 99999999.99, '2026-12-03 12:45:59', N'');
INSERT INTO sales.orders (customer_id, status, total, shipped, at_offset) VALUES
  (1, 'paid', 19.90, '2026-12-05', '2026-12-05 10:00:00.123 +01:00'),
  (1, 'new', 5.00, NULL, NULL),
  (2, 'shipped', 120.00, '2026-12-06', NULL),
  (3, 'paid', 0.10, NULL, NULL);
INSERT INTO dbo.blobs VALUES (1, 0x89504E470D0A1A0A, 1, '01:30:15.250', N'<a b="1"/>'), (2, NULL, NULL, NULL, NULL);
INSERT INTO dbo.log_no_key VALUES ('2026-12-01 00:00:00', N'start');
-- Many rows for limits and cancelling.
CREATE TABLE dbo.numbers (n int NOT NULL PRIMARY KEY);
INSERT INTO dbo.numbers SELECT TOP (200000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL))
  FROM sys.all_objects a CROSS JOIN sys.all_objects b;
GO
SQL
  echo "export DBCRAFT_TEST_MSSQL=$URL"
}

stop() {
  podman rm -f "$NAME" >/dev/null 2>&1 || true
}

case "${1:-}" in
  start) start ;;
  stop) stop ;;
  test)
    # A server that was already running (e.g. started for trying the app) stays running;
    # only a server started here is stopped again.
    if running; then
      echo "using the running test server (it keeps running)"
    else
      start >/dev/null
      trap stop EXIT
    fi
    DBCRAFT_TEST_MSSQL=$URL cargo test --workspace mssql -- --test-threads=4
    ;;
  *) echo "usage: $0 start|stop|test"; exit 2 ;;
esac
