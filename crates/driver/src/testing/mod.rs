//! A small SSH server for tests: user `test` with password `secret` or one of the client keys,
//! and `direct-tcpip` forwarding (what DBCraft's tunnel uses). Built on FTPCraft's test server.
//!
//! The keys in this folder were generated with `ssh-keygen` for FTPCraft's tests only and copied
//! from there; they protect nothing. The `.ppk` files are the same client keys converted with
//! PuTTYgen 0.83 (format 3; passphrase of `client_pp_ed25519*` is `geheim`).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use russh::keys::HashAlg;
use russh::server::{Auth, ChannelOpenHandle, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelOpenFailure};

pub const USER: &str = "test";
pub const PASSWORD: &str = "secret";
pub const PASSPHRASE: &str = "geheim";
const SERVER_KEY: &str = include_str!("server_ed25519");
const CLIENT_PUB: &str = include_str!("client_ed25519.pub");
const CLIENT_PP_PUB: &str = include_str!("client_pp_ed25519.pub");

/// Path of a test client key file (`client_ed25519`, `client_pp_ed25519`, `….ppk`).
pub fn key_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testing").join(name)
}

pub struct TestServer {
    pub port: u16,
    /// `SHA256:…` of the server key.
    pub fingerprint: String,
    /// SSH logins so far (to see whether connections share one tunnel).
    pub logins: Arc<AtomicUsize>,
}

/// Start a server on a free port of 127.0.0.1.
pub fn start() -> Option<TestServer> {
    let key = russh::keys::decode_secret_key(SERVER_KEY, None).ok()?;
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
    std_listener.set_nonblocking(true).ok()?;
    let port = std_listener.local_addr().ok()?.port();
    let config = Arc::new(russh::server::Config {
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::ZERO),
        keys: vec![key],
        ..Default::default()
    });
    let logins = Arc::new(AtomicUsize::new(0));
    let counter = logins.clone();
    // Runs until the test process ends.
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        rt.block_on(async move {
            let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else {
                return;
            };
            let mut server = Server { logins: counter };
            let _ = server.run_on_socket(config, &listener).await;
        });
    });
    Some(TestServer {
        port,
        fingerprint,
        logins,
    })
}

fn allowed_keys() -> Vec<russh::keys::PublicKey> {
    [CLIENT_PUB, CLIENT_PP_PUB]
        .iter()
        .filter_map(|k| russh::keys::PublicKey::from_openssh(k.trim()).ok())
        .collect()
}

#[derive(Clone)]
struct Server {
    logins: Arc<AtomicUsize>,
}

impl russh::server::Server for Server {
    type Handler = Ssh;

    fn new_client(&mut self, _: Option<SocketAddr>) -> Ssh {
        Ssh {
            logins: self.logins.clone(),
        }
    }
}

struct Ssh {
    logins: Arc<AtomicUsize>,
}

impl Ssh {
    fn accept(&self) -> Auth {
        self.logins.fetch_add(1, Ordering::SeqCst);
        Auth::Accept
    }
}

impl russh::server::Handler for Ssh {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == USER && password == PASSWORD {
            self.accept()
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        let ok = user == USER && allowed_keys().iter().any(|k| k.key_data() == key.public_key.key_data());
        Ok(if ok { self.accept() } else { Auth::reject() })
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Ok(port) = u16::try_from(port_to_connect) else {
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        };
        match tokio::net::TcpStream::connect((host_to_connect, port)).await {
            Ok(mut tcp) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
                });
            }
            Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }
}
