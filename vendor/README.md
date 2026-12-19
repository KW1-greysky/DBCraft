# Patched dependencies

Copies of crates from crates.io with a small fix that upstream does not have yet. They are
used through `[patch.crates-io]` in the workspace `Cargo.toml` and are not workspace members.
Each copy keeps its own licence files.

## tiberius 0.13.0 (MIT OR Apache-2.0, https://github.com/prisma/tiberius)

Copied unchanged from the crates.io package (without `rust-toolchain`, Nix and Docker files),
then changed in two places, each marked "DBCraft patch":

- `src/client/connection.rs`: `cancel_request` reads whole messages after sending the
  Attention until one ends with the acknowledging DONE token (`DONE_ATTN`). SQL Server ends the
  cancelled response and sends the acknowledgement as a message of its own; the original code
  stopped at the end of the first message, left the acknowledgement on the wire and reported
  "Never got a DONE token acknowledging the Attention signal". Every later request on that
  connection then read the answer of the request before (checked against SQL Server 2022).
  Reading whole packets also works when the result stream was dropped in the middle of a token.
  Returns `()` instead of the DONE token (`Client::cancel_query` never passed it on).
- `src/tds/stream/token.rs`: `flush_done_attention` removed (no longer used);
  `src/tds/codec/token/token_done.rs`: `is_attention` only for tests now.

tiberius' own unit tests (`cargo test --lib --no-default-features --features tds80,rustls`
in `vendor/tiberius`, with a `CARGO_TARGET_DIR` outside the repo): 940 pass; the 19 that fail
read test certificates from `docker/certs`, which was not copied (19.12.2026).

Test: `attention_ack_is_found_at_the_end_of_a_message` in `connection.rs`; against a server
`mssql_time_limit_and_cancel_stop_the_server_and_keep_the_connection` and
`mssql_row_limit_truncates_and_the_connection_goes_on` in `crates/driver/src/mssql_tests.rs`.

To be offered upstream as a pull request; once a release contains the fix, delete
`vendor/tiberius` and the `[patch.crates-io]` entry.
