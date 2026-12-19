//! SSH tunnel (KONZEPT 4.1 and 5): a local port forward inside the process, like `ssh -L`.
//!
//! One SSH connection per database target, shared by every server connection that goes there
//! (main connection, query sessions, the second connection MySQL uses for `KILL QUERY`): a
//! listener on 127.0.0.1 with a random port forwards each accepted TCP connection over its own
//! `direct-tcpip` channel to the database host as the SSH server sees it. The drivers simply
//! connect to that port; TLS still checks the real database host name.
//!
//! The listener exists only while the tunnel lives and only on loopback. A local process
//! could connect to it during that time, as with `ssh -L`, but still needs the database login.
//!
//! Host keys: only the fingerprint the caller passes as trusted is accepted. An unknown or
//! changed key ends the attempt with [`SshProblem`], so the engine can ask the user.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::Duration;

use dbcraft_core::{ConnConfig, SshAuth, SshConfig};
use russh::client;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};

use crate::keys::{self, KeyError};
use crate::{DriverError, ErrorKind, Result};

/// Connecting and logging in to the SSH server.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(dbcraft_core::DEFAULT_CONNECT_TIMEOUT as u64);
/// Forwarded connections at once; more are refused (a local process cannot open thousands
/// of channels on the user's SSH login).
const MAX_FORWARDS: usize = 64;

/// What the caller knows for the login. Never logged (no `Debug`).
#[derive(Clone, Default)]
pub struct SshAccess {
    /// SSH password ([`SshAuth::Password`]) or key passphrase ([`SshAuth::Key`]).
    pub secret: Option<String>,
    /// Trusted fingerprint of the SSH server (`SHA256:…`); `None` = not known yet.
    pub known: Option<String>,
}

/// Why a tunnel could not be opened, when the user can do something about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshProblem {
    /// First contact: show the fingerprint and ask whether to trust it.
    HostKeyUnknown {
        host: String,
        port: u16,
        key_type: String,
        fingerprint: String,
    },
    /// The server shows another key than the trusted one: possibly an attack.
    HostKeyChanged {
        host: String,
        port: u16,
        key_type: String,
        expected: String,
        got: String,
    },
    /// SSH password or key passphrase missing (`wrong: false`) or not accepted.
    SecretNeeded { wrong: bool },
}

pub struct Tunnel {
    local: SocketAddr,
    /// (key type, fingerprint) of the SSH server.
    host_key: (String, String),
    alive: Arc<AtomicBool>,
    /// Why the last forward failed (the SSH server could not reach the database).
    forward_error: Arc<Mutex<Option<String>>>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
    }
}

fn fail(msg: impl Into<String>) -> DriverError {
    DriverError::new(ErrorKind::Connect, msg)
}

fn problem(msg: impl Into<String>, p: SshProblem) -> DriverError {
    let mut e = fail(msg);
    e.ssh = Some(Box::new(p));
    e
}

type Seen = Arc<Mutex<Option<(String, String)>>>;
type Ready = mpsc::Sender<Result<(SocketAddr, (String, String))>>;

struct Checker {
    known: Option<String>,
    seen: Seen,
}

impl client::Handler for Checker {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        let (key_type, fp) = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => (
                key.algorithm().to_string(),
                key.fingerprint(HashAlg::Sha256).to_string(),
            ),
            PublicKeyOrCertificate::Certificate(c) => (
                c.algorithm().to_string(),
                c.public_key().fingerprint(HashAlg::Sha256).to_string(),
            ),
        };
        let ok = self.known.as_deref() == Some(fp.as_str());
        if let Ok(mut s) = self.seen.lock() {
            *s = Some((key_type, fp));
        }
        Ok(ok)
    }
}

impl Tunnel {
    /// Connect to the SSH server, log in and start forwarding to `db_host:db_port`
    /// (waits at most [`CONNECT_TIMEOUT`]).
    pub fn open(ssh: &SshConfig, db_host: &str, db_port: u16, access: &SshAccess) -> Result<Self> {
        Self::open_wait(ssh, db_host, db_port, access, CONNECT_TIMEOUT)
    }

    /// Like [`Tunnel::open`], waiting at most `wait` for the SSH server.
    pub fn open_wait(ssh: &SshConfig, db_host: &str, db_port: u16, access: &SshAccess, wait: Duration) -> Result<Self> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let forward_error = Arc::new(Mutex::new(None));
        let job = Job {
            ssh: ssh.clone(),
            target: (db_host.trim().to_string(), db_port),
            access: access.clone(),
            alive: alive.clone(),
            forward_error: forward_error.clone(),
            wait,
        };
        std::thread::Builder::new()
            .name("ssh-tunnel".into())
            .spawn(move || job.run(stop_rx, ready_tx))
            .map_err(|e| fail(e.to_string()))?;
        match ready_rx.recv_timeout(wait + Duration::from_secs(5)) {
            Ok(Ok((local, host_key))) => Ok(Self {
                local,
                host_key,
                alive,
                forward_error,
                stop: Some(stop_tx),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(fail(format!(
                "SSH server {}:{} did not answer within {} s",
                ssh.host.trim(),
                ssh.port,
                wait.as_secs()
            ))),
        }
    }

    /// Address the database driver connects to (127.0.0.1, random port).
    pub fn local(&self) -> SocketAddr {
        self.local
    }

    /// `SHA256:…` of the SSH server.
    pub fn fingerprint(&self) -> &str {
        &self.host_key.1
    }

    /// `false` once the SSH connection is gone.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// A database connection through the tunnel failed: say so when the cause is on the SSH
    /// side (server could not reach the database, SSH connection lost).
    pub fn explain(&self, e: DriverError) -> DriverError {
        if e.kind != ErrorKind::Connect {
            return e;
        }
        if let Some(why) = self.forward_error.lock().ok().and_then(|g| g.clone()) {
            return fail(format!("SSH tunnel: {why}"));
        }
        if !self.is_alive() {
            return fail(format!("SSH tunnel closed ({})", e.message));
        }
        e
    }
}

struct Job {
    ssh: SshConfig,
    target: (String, u16),
    access: SshAccess,
    alive: Arc<AtomicBool>,
    forward_error: Arc<Mutex<Option<String>>>,
    wait: Duration,
}

/// Login failures before the tunnel is up.
enum LoginError {
    Network(String),
    Protocol(String),
    Key(KeyError),
    Agent(String),
    Rejected,
}

impl Job {
    fn run(self, stop: tokio::sync::oneshot::Receiver<()>, ready: Ready) {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                self.alive.store(false, Ordering::SeqCst);
                let _ = ready.send(Err(fail(e.to_string())));
                return;
            }
        };
        rt.block_on(self.serve(stop, ready));
    }

    async fn serve(self, mut stop: tokio::sync::oneshot::Receiver<()>, ready: Ready) {
        let seen: Seen = Arc::new(Mutex::new(None));
        let handler = Checker {
            known: self.access.known.clone(),
            seen: seen.clone(),
        };
        let login = tokio::time::timeout(self.wait, login(&self.ssh, &self.access, handler)).await;
        let handle = match login {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => {
                self.alive.store(false, Ordering::SeqCst);
                let _ = ready.send(Err(self.classify(Some(e), &seen)));
                return;
            }
            Err(_) => {
                self.alive.store(false, Ordering::SeqCst);
                let _ = ready.send(Err(self.classify(None, &seen)));
                return;
            }
        };
        let listener = match tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
            Ok(l) => l,
            Err(e) => {
                self.alive.store(false, Ordering::SeqCst);
                let _ = ready.send(Err(fail(format!("SSH tunnel: no local port ({e})"))));
                return;
            }
        };
        let local = match listener.local_addr() {
            Ok(a) => a,
            Err(e) => {
                self.alive.store(false, Ordering::SeqCst);
                let _ = ready.send(Err(fail(format!("SSH tunnel: no local port ({e})"))));
                return;
            }
        };
        let host_key = seen.lock().ok().and_then(|s| s.clone()).unwrap_or_default();
        if ready.send(Ok((local, host_key))).is_err() {
            return;
        }
        let handle = Arc::new(handle);
        let active = Arc::new(AtomicUsize::new(0));
        let mut watch = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = &mut stop => break,
                _ = watch.tick() => {
                    if handle.is_closed() {
                        break;
                    }
                }
                accepted = listener.accept() => match accepted {
                    Ok((tcp, peer)) => {
                        if active.load(Ordering::SeqCst) >= MAX_FORWARDS {
                            continue;
                        }
                        active.fetch_add(1, Ordering::SeqCst);
                        let handle = handle.clone();
                        let active = active.clone();
                        let errors = self.forward_error.clone();
                        let (host, port) = self.target.clone();
                        tokio::spawn(async move {
                            forward(&handle, tcp, &host, port, peer.port(), &errors).await;
                            active.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                    // Out of file handles or similar: wait a little instead of spinning.
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        }
        self.alive.store(false, Ordering::SeqCst);
        let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }

    /// Turn a failed login into a message, with the problem the user can solve.
    fn classify(&self, e: Option<LoginError>, seen: &Seen) -> DriverError {
        let host = self.ssh.host.trim().to_string();
        let port = self.ssh.port;
        // A rejected host key shows up as a generic error; decide from what we saw.
        if let Some((key_type, fp)) = seen.lock().ok().and_then(|s| s.clone())
            && self.access.known.as_deref() != Some(fp.as_str())
        {
            return match &self.access.known {
                Some(expected) => problem(
                    format!(
                        "The SSH server {host}:{port} shows another host key than before ({fp}, trusted: {expected}). \
                         This can mean an attack; connect only after checking the new key."
                    ),
                    SshProblem::HostKeyChanged {
                        host,
                        port,
                        key_type,
                        expected: expected.clone(),
                        got: fp,
                    },
                ),
                None => problem(
                    format!("Unknown SSH host key of {host}:{port}: {key_type} {fp}"),
                    SshProblem::HostKeyUnknown {
                        host,
                        port,
                        key_type,
                        fingerprint: fp,
                    },
                ),
            };
        }
        match e {
            None => fail(format!(
                "SSH server {host}:{port} did not answer within {} s",
                self.wait.as_secs()
            )),
            Some(LoginError::Network(m)) => fail(format!("SSH server {host}:{port}: {m}")),
            Some(LoginError::Protocol(m)) => fail(format!("SSH: {m}")),
            Some(LoginError::Agent(m)) => fail(format!("SSH agent: {m}")),
            Some(LoginError::Key(KeyError::File(m))) => fail(format!("SSH key file: {m}")),
            Some(LoginError::Key(KeyError::Passphrase { wrong })) => problem(
                if wrong {
                    "SSH key: wrong passphrase"
                } else {
                    "SSH key: passphrase needed"
                },
                SshProblem::SecretNeeded { wrong },
            ),
            Some(LoginError::Rejected) => match self.ssh.auth {
                SshAuth::Password => problem(
                    format!("SSH login as {} refused (password)", self.ssh.user.trim()),
                    SshProblem::SecretNeeded {
                        wrong: self.access.secret.is_some(),
                    },
                ),
                SshAuth::Key => fail(format!(
                    "SSH login as {} refused: the server does not accept this key",
                    self.ssh.user.trim()
                )),
                SshAuth::Agent => fail(format!(
                    "SSH login as {} refused: the server accepts none of the agent's keys",
                    self.ssh.user.trim()
                )),
            },
        }
    }
}

async fn login(
    ssh: &SshConfig,
    access: &SshAccess,
    handler: Checker,
) -> std::result::Result<client::Handle<Checker>, LoginError> {
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        ..Default::default()
    });
    let mut handle = client::connect(config, (ssh.host.trim(), ssh.port), handler)
        .await
        .map_err(|e| LoginError::Network(e.to_string()))?;
    let user = ssh.user.trim();
    let proto = |e: russh::Error| LoginError::Protocol(e.to_string());
    let auth = match ssh.auth {
        SshAuth::Password => match access.secret.as_deref() {
            Some(pw) => handle.authenticate_password(user, pw).await.map_err(proto)?,
            None => return Err(LoginError::Rejected),
        },
        SshAuth::Agent => agent_auth(&mut handle, user).await?,
        SshAuth::Key => {
            let key =
                keys::load(&keys::expand_home(&ssh.key_file), access.secret.as_deref()).map_err(LoginError::Key)?;
            let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
            handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
                .map_err(proto)?
        }
    };
    if !auth.success() {
        return Err(LoginError::Rejected);
    }
    Ok(handle)
}

/// Try every key of the running SSH agent (Unix: `SSH_AUTH_SOCK`, Windows: OpenSSH agent).
async fn agent_auth(
    handle: &mut client::Handle<Checker>,
    user: &str,
) -> std::result::Result<client::AuthResult, LoginError> {
    #[cfg(unix)]
    let agent = russh::keys::agent::client::AgentClient::connect_env().await;
    #[cfg(windows)]
    let agent = russh::keys::agent::client::AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await;
    let mut agent = agent.map_err(|e| LoginError::Agent(e.to_string()))?;
    let ids = agent
        .request_identities()
        .await
        .map_err(|e| LoginError::Agent(e.to_string()))?;
    if ids.is_empty() {
        return Err(LoginError::Agent("the agent has no keys".into()));
    }
    let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
    let mut last = client::AuthResult::Failure {
        remaining_methods: russh::MethodSet::empty(),
        partial_success: false,
    };
    for id in ids {
        let key = id.public_key().into_owned();
        if let Ok(r) = handle.authenticate_publickey_with(user, key, hash, &mut agent).await {
            if r.success() {
                return Ok(r);
            }
            last = r;
        }
    }
    Ok(last)
}

/// One forwarded connection: TCP from the driver ↔ `direct-tcpip` channel.
async fn forward(
    handle: &client::Handle<Checker>,
    mut tcp: tokio::net::TcpStream,
    host: &str,
    port: u16,
    from_port: u16,
    errors: &Mutex<Option<String>>,
) {
    let _ = tcp.set_nodelay(true);
    match handle
        .channel_open_direct_tcpip(host, u32::from(port), "127.0.0.1", u32::from(from_port))
        .await
    {
        Ok(channel) => {
            if let Ok(mut e) = errors.lock() {
                *e = None;
            }
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
        }
        Err(e) => {
            if let Ok(mut slot) = errors.lock() {
                *slot = Some(format!("the SSH server could not reach {host}:{port} ({e})"));
            }
        }
    }
}

// ---- shared tunnels -------------------------------------------------------------------------

fn registry() -> &'static Mutex<HashMap<String, Weak<Tunnel>>> {
    static TUNNELS: OnceLock<Mutex<HashMap<String, Weak<Tunnel>>>> = OnceLock::new();
    TUNNELS.get_or_init(Default::default)
}

/// The open tunnel for this target and login, or a new one. A tunnel closes when the last
/// connection using it is dropped. Reused only while alive and with the trusted host key.
pub fn shared(cfg: &ConnConfig, ssh: &SshConfig, access: &SshAccess) -> Result<Arc<Tunnel>> {
    let key = format!(
        "{}@{}:{}|{:?}|{}|{}:{}",
        ssh.user.trim(),
        ssh.host.trim().to_ascii_lowercase(),
        ssh.port,
        ssh.auth,
        ssh.key_file.trim(),
        cfg.host.trim().to_ascii_lowercase(),
        cfg.port
    );
    if let Ok(map) = registry().lock()
        && let Some(t) = map.get(&key).and_then(Weak::upgrade)
        && t.is_alive()
        && access.known.as_deref() == Some(t.fingerprint())
    {
        return Ok(t);
    }
    if ssh.host.trim().is_empty() || ssh.user.trim().is_empty() {
        return Err(fail("SSH tunnel: host and user are needed"));
    }
    let t = Arc::new(Tunnel::open_wait(ssh, &cfg.host, cfg.port, access, cfg.connect_wait())?);
    if let Ok(mut map) = registry().lock() {
        map.retain(|_, w| w.strong_count() > 0);
        map.insert(key, Arc::downgrade(&t));
    }
    Ok(t)
}
