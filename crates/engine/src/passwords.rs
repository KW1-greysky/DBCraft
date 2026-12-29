//! Saving and looking up passwords: system keychain or DBCraft's vault (from FTPCraft).
//!
//! Passwords are filed under `kind://user@host:port`, so renaming a connection keeps its
//! password and two connections to the same login share it. Sessions without a store (demo,
//! tests) never touch the keychain.

use dbcraft_core::ConnConfig;
use dbcraft_i18n::{tr, trf};

use crate::store::{PasswordStore, keychain};
use crate::{Event, LogKind, Session};

pub(crate) fn account(c: &ConnConfig) -> String {
    let kind = match c.kind {
        dbcraft_core::DbKind::MySql => "mysql",
        dbcraft_core::DbKind::MariaDb => "mariadb",
        dbcraft_core::DbKind::MsSql => "mssql",
        // Has no password; the file keeps the account unique anyway.
        dbcraft_core::DbKind::Sqlite => return format!("sqlite://{}", c.file),
    };
    format!("{kind}://{}@{}:{}", c.user.trim(), c.host.trim(), c.port)
}

/// Account of the SSH secret: the password under `ssh://user@host:port`, a key passphrase
/// under `sshkey://<key file>`; the agent needs none.
pub(crate) fn ssh_account(s: &dbcraft_core::SshConfig) -> Option<String> {
    match s.auth {
        dbcraft_core::SshAuth::Password => Some(format!("ssh://{}@{}:{}", s.user.trim(), s.host.trim(), s.port)),
        dbcraft_core::SshAuth::Key => Some(format!(
            "sshkey://{}",
            dbcraft_driver::keys::expand_home(&s.key_file).display()
        )),
        dbcraft_core::SshAuth::Agent => None,
    }
}

/// Where a password ended up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stored {
    Vault,
    Keychain,
    /// No store (demo, tests): kept for this session only.
    SessionOnly,
    /// Not saved: the message (translated) says why; kept for this session only.
    Failed(String),
}

impl Session {
    pub(crate) fn store_password(&mut self, account: &str, password: &str) -> Stored {
        if self.store.is_none() {
            return Stored::SessionOnly;
        }
        match self.settings.password_store {
            PasswordStore::Vault => match self.vault.as_mut() {
                Some(v) if v.unlocked() => match v.set(account, password) {
                    Ok(()) => Stored::Vault,
                    Err(e) => Stored::Failed(e.to_string()),
                },
                Some(v) if v.exists() => Stored::Failed(
                    tr("The password vault is locked; unlock it to save the password. Kept for this session only.")
                        .into(),
                ),
                _ => Stored::Failed(
                    tr("Create the password vault in the settings first; the password is kept for this session only.")
                        .into(),
                ),
            },
            PasswordStore::Keychain => match keychain::set(account, password) {
                Ok(()) => Stored::Keychain,
                Err(e) => Stored::Failed(trf(
                    "Keychain not available ({detail}); the password is kept for this session only.",
                    &[("detail", &e)],
                )),
            },
        }
    }

    /// Save where the settings say; problems become a log line and a notice, never an error.
    pub(crate) fn save_password(&mut self, conn: dbcraft_core::ConnId, account: &str, password: &str) {
        match self.store_password(account, password) {
            Stored::Vault => self.log(conn, LogKind::Info, tr("Password saved in the DBCraft vault")),
            Stored::Keychain => self.log(conn, LogKind::Info, tr("Password saved in the system keychain")),
            Stored::SessionOnly => {}
            Stored::Failed(msg) => {
                self.log(conn, LogKind::Error, msg.clone());
                self.events.push(Event::Notice(msg));
            }
        }
    }

    /// Saved password. `Err(())` = it would be in the vault, which is locked.
    pub(crate) fn saved_password(&mut self, account: &str) -> std::result::Result<Option<String>, ()> {
        if self.store.is_none() {
            return Ok(None);
        }
        match self.settings.password_store {
            PasswordStore::Vault => match &self.vault {
                Some(v) if v.unlocked() => Ok(v.get(account).ok().flatten()),
                Some(v) if v.exists() => Err(()),
                _ => Ok(None),
            },
            PasswordStore::Keychain => Ok(keychain::get(account)),
        }
    }

    pub(crate) fn forget_password(&mut self, account: &str) {
        if self.store.is_none() {
            return;
        }
        if let Some(v) = self.vault.as_mut() {
            let _ = v.remove(account);
        }
        keychain::delete(account);
    }
}
