//! One key for what DBCraft keeps encrypted on this computer (history, saved queries, ER
//! diagrams), fetched without ever asking the user.
//!
//! The key is kept by the system's password store. On macOS DBCraft goes through Apple's
//! `/usr/bin/security`: the app is only ad hoc signed, so with its own keychain item macOS
//! would ask again after every update, while the tool stays the same. That protects copies of
//! the files and backups; it does not protect against programs running as the same user.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::store::SERVICE;

const ACCOUNT: &str = "dbcraft://local-data";
const NONCE: usize = 24;

pub(crate) type Key = Zeroizing<[u8; 32]>;

/// Where the key comes from.
#[derive(Default)]
pub enum KeySource {
    /// Tests and sessions on a chosen folder: no key, the system is never touched.
    #[default]
    Off,
    /// The system's password store.
    System,
    /// A fixed key, for tests.
    #[cfg(test)]
    Fixed([u8; 32]),
}

#[derive(Default)]
pub(crate) struct LocalKey {
    pub(crate) source: KeySource,
    /// Asked once per start; "not available" is remembered too.
    asked: Option<Option<Key>>,
}

impl LocalKey {
    pub(crate) fn get(&mut self) -> Option<Key> {
        match &self.source {
            KeySource::Off => None,
            #[cfg(test)]
            KeySource::Fixed(k) => Some(Zeroizing::new(*k)),
            KeySource::System => self.asked.get_or_insert_with(system_key).clone(),
        }
    }
}

enum Stored {
    Key(Key),
    Missing,
    /// Refused, locked or broken: never replace what may be there.
    Unavailable,
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn parse(text: &str) -> Option<Key> {
    let text = text.trim();
    let mut key = Zeroizing::new([0u8; 32]);
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(key)
}

fn system_key() -> Option<Key> {
    match read() {
        Stored::Key(k) => Some(k),
        Stored::Unavailable => None,
        Stored::Missing => {
            let mut fresh = Zeroizing::new([0u8; 32]);
            getrandom::fill(fresh.as_mut()).ok()?;
            add(&Zeroizing::new(hex(fresh.as_ref())));
            // Read back: it must really be there, and another instance may have been faster.
            match read() {
                Stored::Key(k) => Some(k),
                _ => None,
            }
        }
    }
}

#[cfg(target_os = "macos")]
const SECURITY: &str = "/usr/bin/security";
/// `security` ends with this when there is no such item.
#[cfg(target_os = "macos")]
const NOT_FOUND: i32 = 44;

/// Run `security`, with `input` on its standard input. `None` = it did not finish (a locked
/// keychain asks for its password; nobody answered).
#[cfg(target_os = "macos")]
fn security(args: &[&str], input: &str) -> Option<std::process::Output> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut child = Command::new(SECURITY)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(input.as_bytes()).ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if started.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn read() -> Stored {
    let Some(out) = security(&["find-generic-password", "-s", SERVICE, "-a", ACCOUNT, "-w"], "") else {
        return Stored::Unavailable;
    };
    let text = Zeroizing::new(out.stdout);
    if out.status.success() {
        std::str::from_utf8(&text)
            .ok()
            .and_then(parse)
            .map_or(Stored::Unavailable, Stored::Key)
    } else if out.status.code() == Some(NOT_FOUND) {
        Stored::Missing
    } else {
        Stored::Unavailable
    }
}

/// The key goes in over standard input, not as an argument other processes could see. An
/// existing item is never overwritten.
#[cfg(target_os = "macos")]
fn add(key: &str) {
    let line = Zeroizing::new(format!("add-generic-password -s {SERVICE} -a {ACCOUNT} -w {key}\n"));
    let _ = security(&["-i"], &line);
}

#[cfg(not(target_os = "macos"))]
fn read() -> Stored {
    let Ok(entry) = keyring::Entry::new(SERVICE, ACCOUNT) else {
        return Stored::Unavailable;
    };
    match entry.get_password().map(Zeroizing::new) {
        Ok(text) => parse(&text).map_or(Stored::Unavailable, Stored::Key),
        Err(keyring::Error::NoEntry) => Stored::Missing,
        Err(_) => Stored::Unavailable,
    }
}

#[cfg(not(target_os = "macos"))]
fn add(key: &str) {
    if let Ok(entry) = keyring::Entry::new(SERVICE, ACCOUNT) {
        let _ = entry.set_password(key);
    }
}

/// `magic` + nonce + XChaCha20-Poly1305; `aad` ties the content to its place.
pub(crate) fn seal(key: &Key, magic: &[u8], aad: &[u8], plain: &[u8]) -> Option<Vec<u8>> {
    let mut nonce = [0u8; NONCE];
    getrandom::fill(&mut nonce).ok()?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_ref()).ok()?;
    let n = XNonce::try_from(&nonce[..]).ok()?;
    let data = cipher.encrypt(&n, Payload { msg: plain, aad }).ok()?;
    Some([magic, &nonce, &data].concat())
}

pub(crate) fn unseal(key: &Key, magic: &[u8], aad: &[u8], bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let (nonce, data) = bytes.strip_prefix(magic)?.split_at_checked(NONCE)?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_ref()).ok()?;
    let n = XNonce::try_from(nonce).ok()?;
    cipher.decrypt(&n, Payload { msg: data, aad }).ok().map(Zeroizing::new)
}
