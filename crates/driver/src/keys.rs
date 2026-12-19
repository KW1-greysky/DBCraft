//! Loading SSH private keys: OpenSSH, PEM (PKCS#1/5/8) and PuTTY (`.ppk` v2 and v3).
//! Taken over from FTPCraft (same author, same licence).
//!
//! Decoding itself is russh's. This module adds what a key file from somewhere else needs:
//! a size limit, limits for the Argon2 parameters of `.ppk` v3 files (they decide how much
//! memory and time decoding takes, and come straight from the file), and a clear answer to
//! "does this key need a passphrase, and was the given one wrong?".

use std::io::Read;
use std::path::{Path, PathBuf};

use russh::keys::PrivateKey;

/// Largest key file read. A 16384-bit RSA key in any format stays well below this.
pub const MAX_KEY_FILE: u64 = 64 * 1024;
/// Argon2 limits for `.ppk` v3. PuTTYgen's defaults are 8 MiB, a pass count tuned to about
/// 100 ms, and 1 lane; the limits leave a lot of room above that.
const MAX_ARGON2_KIB: u64 = 256 * 1024;
const MAX_ARGON2_PASSES: u64 = 10_000;
const MAX_ARGON2_LANES: u64 = 16;

const PPK_PREFIX: &str = "PuTTY-User-Key-File-";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyError {
    /// The key is encrypted and the passphrase is missing (`wrong: false`) or wrong.
    Passphrase { wrong: bool },
    /// File missing, too big, not a key, unsupported, unsafe parameters.
    File(String),
}

/// `~/…` and `~\…` relative to the home folder (HOME, on Windows USERPROFILE).
pub fn expand_home(path: &str) -> PathBuf {
    let p = path.trim();
    let rest = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\"));
    match (
        rest,
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")),
    ) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(p),
    }
}

/// Read and decode the private key in `path`.
pub fn load(path: &Path, passphrase: Option<&str>) -> Result<PrivateKey, KeyError> {
    let text = read_text(path)?;
    decode(&text, passphrase)
}

/// Decode a key from its file contents; see [`load`].
pub fn decode(text: &str, passphrase: Option<&str>) -> Result<PrivateKey, KeyError> {
    let ppk = text.trim_start().starts_with(PPK_PREFIX);
    if ppk {
        check_ppk(text)?;
    }
    let encrypted = is_encrypted(text, ppk);
    let passphrase = passphrase.filter(|p| !p.is_empty());
    if encrypted && passphrase.is_none() {
        return Err(KeyError::Passphrase { wrong: false });
    }
    russh::keys::decode_secret_key(text, passphrase).map_err(|e| {
        if encrypted {
            KeyError::Passphrase { wrong: true }
        } else {
            KeyError::File(e.to_string())
        }
    })
}

fn read_text(path: &Path) -> Result<String, KeyError> {
    let file = std::fs::File::open(path).map_err(|e| KeyError::File(format!("{}: {e}", path.display())))?;
    let mut bytes = Vec::new();
    file.take(MAX_KEY_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| KeyError::File(format!("{}: {e}", path.display())))?;
    if bytes.len() as u64 > MAX_KEY_FILE {
        return Err(KeyError::File(format!(
            "{}: larger than {} KB, not a key file",
            path.display(),
            MAX_KEY_FILE / 1024
        )));
    }
    String::from_utf8(bytes).map_err(|_| KeyError::File(format!("{}: not a text key file", path.display())))
}

/// `true` if the key can only be read with a passphrase.
fn is_encrypted(text: &str, ppk: bool) -> bool {
    if ppk {
        return header(text, "Encryption").is_some_and(|v| v != "none");
    }
    if text.contains("BEGIN ENCRYPTED PRIVATE KEY") || text.contains("Proc-Type: 4,ENCRYPTED") {
        return true;
    }
    matches!(
        russh::keys::decode_secret_key(text, None),
        Err(russh::keys::Error::KeyIsEncrypted)
    )
}

/// Refuse `.ppk` files whose Argon2 parameters would take unreasonable memory or time.
fn check_ppk(text: &str) -> Result<(), KeyError> {
    if let Some(cipher) = header(text, "Encryption")
        && cipher != "none"
        && cipher != "aes256-cbc"
    {
        return Err(KeyError::File(format!(
            "PuTTY key: encryption {cipher} is not supported"
        )));
    }
    let limits = [
        ("Argon2-Memory", MAX_ARGON2_KIB),
        ("Argon2-Passes", MAX_ARGON2_PASSES),
        ("Argon2-Parallelism", MAX_ARGON2_LANES),
    ];
    for (name, max) in limits {
        let Some(value) = header(text, name) else { continue };
        match value.parse::<u64>() {
            Ok(n) if n <= max => {}
            _ => {
                return Err(KeyError::File(format!(
                    "PuTTY key: {name} {value} is above the limit of {max}"
                )));
            }
        }
    }
    Ok(())
}

/// Value of a `Name: value` header line in a `.ppk` file (headers come before the key lines,
/// which cannot contain ": ").
fn header<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|l| l.split_once(": "))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testing").join(name);
        std::fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn plain_keys_load_without_passphrase() {
        for name in ["client_ed25519", "client_ed25519.ppk"] {
            assert!(decode(&fixture(name), None).is_ok(), "{name}");
            // A passphrase for a key that has none is ignored.
            assert!(decode(&fixture(name), Some("geheim")).is_ok(), "{name}");
        }
    }

    #[test]
    fn encrypted_keys_ask_for_the_passphrase() {
        for name in ["client_pp_ed25519", "client_pp_ed25519.ppk"] {
            let text = fixture(name);
            assert!(decode(&text, Some("geheim")).is_ok(), "{name}");
            assert_eq!(
                decode(&text, None).err(),
                Some(KeyError::Passphrase { wrong: false }),
                "{name}"
            );
            assert_eq!(
                decode(&text, Some("")).err(),
                Some(KeyError::Passphrase { wrong: false }),
                "{name}"
            );
            assert_eq!(
                decode(&text, Some("nope")).err(),
                Some(KeyError::Passphrase { wrong: true }),
                "{name}"
            );
        }
    }

    #[test]
    fn hostile_ppk_parameters_are_refused_before_decoding() {
        let good = fixture("client_pp_ed25519.ppk");
        for (line, bad) in [
            ("Argon2-Memory: 8192", "Argon2-Memory: 4294967295"),
            ("Argon2-Parallelism: 1", "Argon2-Parallelism: 255"),
        ] {
            assert!(good.contains(line));
            let text = good.replace(line, bad);
            assert!(matches!(decode(&text, Some("geheim")), Err(KeyError::File(_))), "{bad}");
        }
    }

    #[test]
    fn broken_or_big_files_are_errors_not_panics() {
        for text in ["", "not a key", "PuTTY-User-Key-File-3: ssh-ed25519\n"] {
            assert!(matches!(decode(text, None), Err(KeyError::File(_))), "{text:?}");
        }
        let Ok(dir) = tempfile::tempdir() else { return };
        let big = dir.path().join("big.ppk");
        let _ = std::fs::write(&big, vec![b'a'; MAX_KEY_FILE as usize + 1]);
        assert!(matches!(load(&big, None), Err(KeyError::File(m)) if m.contains("larger")));
        assert!(matches!(
            load(&dir.path().join("missing"), None),
            Err(KeyError::File(_))
        ));
    }

    #[test]
    fn home_is_expanded() {
        let p = expand_home("~/.ssh/id_ed25519");
        assert!(!p.starts_with("~"));
        assert_eq!(expand_home("/etc/key"), PathBuf::from("/etc/key"));
    }
}
