//! SSH tunnel against the in-process test server ([`crate::testing`]). The forwarding target
//! is a small echo server; with `DBCRAFT_TEST_MYSQL` / `DBCRAFT_TEST_MSSQL` also real databases.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::time::Duration;

use dbcraft_core::{ConnConfig, DbKind, Limits, Outcome, SshAuth, SshConfig, TlsMode};

use crate::testing::{self, PASSPHRASE, PASSWORD, USER};
use crate::tunnel::{SshAccess, SshProblem, Tunnel, shared};
use crate::{CancelToken, DriverError, ErrorKind};

type T = Result<(), String>;

/// Echo server on 127.0.0.1: sends back what it gets, for every connection.
fn echo() -> Result<u16, String> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 1024];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 || s.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    Ok(port)
}

fn ssh(port: u16, auth: SshAuth, key: &str) -> SshConfig {
    SshConfig {
        host: "127.0.0.1".into(),
        port,
        user: USER.into(),
        auth,
        key_file: if key.is_empty() {
            String::new()
        } else {
            testing::key_path(key).to_string_lossy().into_owned()
        },
    }
}

fn access(secret: Option<&str>, known: &str) -> SshAccess {
    SshAccess {
        secret: secret.map(str::to_string),
        known: Some(known.to_string()).filter(|k| !k.is_empty()),
    }
}

fn server() -> Result<testing::TestServer, String> {
    testing::start().ok_or_else(|| "test server did not start".to_string())
}

/// Send a line through the tunnel and read it back.
fn roundtrip(local: SocketAddr) -> T {
    let mut s = TcpStream::connect(local).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    s.write_all(b"hello tunnel").map_err(|e| e.to_string())?;
    let mut buf = [0u8; 12];
    s.read_exact(&mut buf).map_err(|e| e.to_string())?;
    assert_eq!(&buf, b"hello tunnel");
    Ok(())
}

fn problem(r: Result<Tunnel, DriverError>) -> Option<SshProblem> {
    r.err().and_then(|e| e.ssh).map(|p| *p)
}

#[test]
fn unknown_and_changed_host_keys_are_refused() -> T {
    let srv = server()?;
    let target = echo()?;
    let cfg = ssh(srv.port, SshAuth::Password, "");
    match problem(Tunnel::open(&cfg, "127.0.0.1", target, &access(Some(PASSWORD), ""))) {
        Some(SshProblem::HostKeyUnknown { fingerprint, port, .. }) => {
            assert_eq!(fingerprint, srv.fingerprint);
            assert_eq!(port, srv.port);
        }
        other => return Err(format!("expected unknown host key, got {other:?}")),
    }
    let p = problem(Tunnel::open(
        &cfg,
        "127.0.0.1",
        target,
        &access(Some(PASSWORD), "SHA256:other"),
    ));
    assert!(
        matches!(&p, Some(SshProblem::HostKeyChanged { expected, got, .. }) if expected == "SHA256:other" && *got == srv.fingerprint),
        "{p:?}"
    );
    // Nobody logged in: the password was never sent to an unchecked server.
    assert_eq!(srv.logins.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn password_login_forwards_and_asks_for_missing_or_wrong_passwords() -> T {
    let srv = server()?;
    let target = echo()?;
    let cfg = ssh(srv.port, SshAuth::Password, "");
    let fp = srv.fingerprint.clone();
    assert_eq!(
        problem(Tunnel::open(&cfg, "127.0.0.1", target, &access(None, &fp))),
        Some(SshProblem::SecretNeeded { wrong: false })
    );
    assert_eq!(
        problem(Tunnel::open(&cfg, "127.0.0.1", target, &access(Some("nope"), &fp))),
        Some(SshProblem::SecretNeeded { wrong: true })
    );
    let t = Tunnel::open(&cfg, "127.0.0.1", target, &access(Some(PASSWORD), &fp)).map_err(|e| e.message)?;
    assert!(t.local().ip().is_loopback());
    roundtrip(t.local())?;
    roundtrip(t.local())?;
    Ok(())
}

#[test]
fn key_files_openssh_and_putty_with_passphrase() -> T {
    let srv = server()?;
    let target = echo()?;
    let fp = srv.fingerprint.clone();
    for key in ["client_ed25519", "client_ed25519.ppk"] {
        let t = Tunnel::open(
            &ssh(srv.port, SshAuth::Key, key),
            "127.0.0.1",
            target,
            &access(None, &fp),
        )
        .map_err(|e| format!("{key}: {}", e.message))?;
        roundtrip(t.local())?;
    }
    for key in ["client_pp_ed25519", "client_pp_ed25519.ppk"] {
        let cfg = ssh(srv.port, SshAuth::Key, key);
        assert_eq!(
            problem(Tunnel::open(&cfg, "127.0.0.1", target, &access(None, &fp))),
            Some(SshProblem::SecretNeeded { wrong: false }),
            "{key}"
        );
        assert_eq!(
            problem(Tunnel::open(&cfg, "127.0.0.1", target, &access(Some("nope"), &fp))),
            Some(SshProblem::SecretNeeded { wrong: true }),
            "{key}"
        );
        let t = Tunnel::open(&cfg, "127.0.0.1", target, &access(Some(PASSPHRASE), &fp))
            .map_err(|e| format!("{key}: {}", e.message))?;
        roundtrip(t.local())?;
    }
    let missing = Tunnel::open(
        &ssh(srv.port, SshAuth::Key, "no_such_key"),
        "127.0.0.1",
        target,
        &access(None, &fp),
    );
    assert!(missing.is_err_and(|e| e.ssh.is_none() && e.message.contains("key file")));
    Ok(())
}

#[test]
fn unreachable_database_and_dead_ssh_server_are_explained() -> T {
    let srv = server()?;
    // A port nobody listens on.
    let closed = TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_err(|e| e.to_string())?
        .port();
    let cfg = ssh(srv.port, SshAuth::Password, "");
    let t =
        Tunnel::open(&cfg, "127.0.0.1", closed, &access(Some(PASSWORD), &srv.fingerprint)).map_err(|e| e.message)?;
    let mut s = TcpStream::connect(t.local()).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 4];
    // The forward fails: the local side is closed without data.
    assert!(matches!(s.read(&mut buf), Ok(0) | Err(_)));
    let e = t.explain(DriverError::new(ErrorKind::Connect, "early eof"));
    assert!(e.message.contains("could not reach"), "{}", e.message);

    let nobody = ssh(closed, SshAuth::Password, "");
    let e = Tunnel::open(&nobody, "127.0.0.1", closed, &access(Some(PASSWORD), ""));
    assert!(e.is_err_and(|e| e.ssh.is_none() && e.message.contains("SSH server")));
    Ok(())
}

#[test]
fn connections_share_one_tunnel_until_the_last_is_gone() -> T {
    let srv = server()?;
    let target = echo()?;
    let mut db = ConnConfig::new(1, "t", DbKind::MariaDb, "127.0.0.1", "u");
    db.port = target;
    let sc = ssh(srv.port, SshAuth::Password, "");
    let a = access(Some(PASSWORD), &srv.fingerprint);
    let one = shared(&db, &sc, &a).map_err(|e| e.message)?;
    let two = shared(&db, &sc, &a).map_err(|e| e.message)?;
    assert_eq!(one.local(), two.local());
    assert_eq!(srv.logins.load(Ordering::SeqCst), 1);
    let local = one.local();
    drop(one);
    drop(two);
    // The listener closes with the last user.
    let mut closed = false;
    for _ in 0..100 {
        if TcpStream::connect(local).is_err() {
            closed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(closed, "the local port stays open after the tunnel is gone");
    let three = shared(&db, &sc, &a).map_err(|e| e.message)?;
    roundtrip(three.local())?;
    assert_eq!(srv.logins.load(Ordering::SeqCst), 2);
    Ok(())
}

/// `scheme://user:pass@host:port/db` from the environment.
fn target(var: &str, kind: DbKind) -> Option<(ConnConfig, String)> {
    let url = std::env::var(var).ok()?;
    let (_, rest) = url.split_once("://")?;
    let (auth, hostpart) = rest.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.split_once(':')?;
    let mut c = ConnConfig::new(1, "test", kind, host, user);
    c.port = port.parse().ok()?;
    c.database = db.into();
    c.tls = TlsMode::Required;
    Some((c, pass.to_string()))
}

fn select_one(var: &str, kind: DbKind) -> T {
    let Some((mut cfg, pass)) = target(var, kind) else {
        eprintln!("skipped: {var} is not set");
        return Ok(());
    };
    let srv = server()?;
    cfg.ssh = Some(ssh(srv.port, SshAuth::Password, ""));
    let a = access(Some(PASSWORD), &srv.fingerprint);
    let mut c = crate::connect_with(&cfg, Some(&pass), &a).map_err(|e| e.message)?;
    let out = c
        .execute(
            "",
            "SELECT 41 + 1 AS answer",
            &[],
            &Limits::default(),
            &CancelToken::new(),
        )
        .map_err(|e| e.message)?;
    match out {
        Outcome::Rows(rs) => assert_eq!(rs.rows.len(), 1),
        other => return Err(format!("expected rows, got {other:?}")),
    }
    // A second connection (query session) goes through the same tunnel.
    let _second = crate::connect_with(&cfg, Some(&pass), &a).map_err(|e| e.message)?;
    assert_eq!(srv.logins.load(Ordering::SeqCst), 1);
    Ok(())
}

/// Through a real OpenSSH server: `DBCRAFT_TEST_SSH=user:password@host:port` plus
/// `DBCRAFT_TEST_MYSQL` (the database address as the SSH server sees it).
#[test]
fn mysql_through_real_openssh() -> T {
    let (Ok(ssh_url), Some((mut cfg, pass))) = (
        std::env::var("DBCRAFT_TEST_SSH"),
        target("DBCRAFT_TEST_MYSQL", DbKind::MariaDb),
    ) else {
        eprintln!("skipped: DBCRAFT_TEST_SSH or DBCRAFT_TEST_MYSQL is not set");
        return Ok(());
    };
    let (auth, hostport) = ssh_url
        .rsplit_once('@')
        .ok_or("DBCRAFT_TEST_SSH: user:password@host:port")?;
    let (user, password) = auth.split_once(':').ok_or("DBCRAFT_TEST_SSH: user:password")?;
    let (host, port) = hostport.rsplit_once(':').ok_or("DBCRAFT_TEST_SSH: host:port")?;
    cfg.ssh = Some(SshConfig {
        host: host.into(),
        port: port.parse().map_err(|_| "DBCRAFT_TEST_SSH: port")?,
        user: user.into(),
        auth: SshAuth::Password,
        key_file: String::new(),
    });
    let mut a = access(Some(password), "");
    // First contact: the key is shown, then trusted.
    let first = crate::connect_with(&cfg, Some(&pass), &a)
        .err()
        .and_then(|e| e.ssh)
        .map(|p| *p);
    let Some(SshProblem::HostKeyUnknown { fingerprint, .. }) = first else {
        return Err(format!("expected an unknown host key, got {first:?}"));
    };
    a.known = Some(fingerprint);
    let mut c = crate::connect_with(&cfg, Some(&pass), &a).map_err(|e| e.message)?;
    let out = c
        .execute("", "SELECT 1", &[], &Limits::default(), &CancelToken::new())
        .map_err(|e| e.message)?;
    assert!(matches!(out, Outcome::Rows(rs) if rs.rows.len() == 1));
    // Cancelling uses a second connection (KILL QUERY): through the same tunnel.
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        trigger.cancel();
    });
    let slow = c.execute("", "SELECT SLEEP(10)", &[], &Limits::default(), &cancel);
    assert!(matches!(&slow, Err(e) if e.kind == ErrorKind::Cancelled), "{slow:?}");
    Ok(())
}

#[test]
fn mysql_through_the_tunnel() -> T {
    select_one("DBCRAFT_TEST_MYSQL", DbKind::MariaDb)
}

#[test]
fn mssql_through_the_tunnel() -> T {
    select_one("DBCRAFT_TEST_MSSQL", DbKind::MsSql)
}
