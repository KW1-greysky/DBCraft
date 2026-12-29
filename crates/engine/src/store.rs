//! Saved connections, settings and passwords (code from FTPCraft, adapted).
//!
//! Connections and settings are JSON files in DBCraft's config folder; passwords never are:
//! they go to the system keychain or DBCraft's own vault (`vault.rs`).

use std::path::{Path, PathBuf};

use dbcraft_core::ConnConfig;
use serde::{Deserialize, Serialize};

const SERVICE: &str = "DBCraft";
/// Largest config file we read.
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// Folder for DBCraft's files. `DBCRAFT_CONFIG_DIR` overrides it (tests, portable use).
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("DBCRAFT_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("DBCraft"));
    }
    if cfg!(target_os = "macos") {
        return std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/DBCraft"));
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|c| c.join("dbcraft"))
}

/// Write a file atomically (temp file + rename), readable by the user only (0600 in a 0700
/// folder on Unix; Windows keeps the per-user ACL of the profile folder).
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)
}

fn read(path: &Path) -> Option<String> {
    let small = std::fs::metadata(path).map(|m| m.len() <= MAX_FILE).unwrap_or(false);
    if small {
        std::fs::read_to_string(path).ok()
    } else {
        None
    }
}

/// Where passwords are saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PasswordStore {
    /// Windows Credential Manager, macOS Keychain, Secret Service on Linux.
    #[default]
    Keychain,
    /// DBCraft's own vault with a master password.
    Vault,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default)]
    pub password_store: PasswordStore,
    /// Keep the query history across restarts (it may contain data in SQL text).
    #[serde(default = "yes")]
    pub keep_history: bool,
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            password_store: PasswordStore::default(),
            keep_history: true,
        }
    }
}

/// A query saved under a name, per connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedQuery {
    pub id: u32,
    pub conn: dbcraft_core::ConnId,
    pub name: String,
    #[serde(default)]
    pub db: String,
    pub sql: String,
}

#[derive(Serialize, Deserialize)]
struct QueriesFile {
    version: u32,
    queries: Vec<SavedQuery>,
}

#[derive(Serialize, Deserialize)]
struct HistoryFile {
    version: u32,
    entries: Vec<crate::HistoryEntry>,
}

#[derive(Serialize, Deserialize)]
struct ConnectionsFile {
    version: u32,
    connections: Vec<ConnConfig>,
}

#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn vault_path(&self) -> PathBuf {
        self.dir.join("vault.json")
    }

    /// Saved connections; a damaged file is reported, not silently replaced.
    pub fn load_connections(&self) -> Result<Vec<ConnConfig>, String> {
        let path = self.dir.join("connections.json");
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = read(&path).ok_or_else(|| format!("{} cannot be read", path.display()))?;
        serde_json::from_str::<ConnectionsFile>(&text)
            .map(|f| f.connections)
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn save_connections(&self, conns: &[ConnConfig]) -> std::io::Result<()> {
        // The demo connections are never written.
        let real: Vec<ConnConfig> = conns.iter().filter(|c| c.demo.is_none()).cloned().collect();
        let text = serde_json::to_string_pretty(&ConnectionsFile {
            version: 1,
            connections: real,
        })
        .map_err(std::io::Error::other)?;
        write_private(&self.dir.join("connections.json"), text.as_bytes())
    }

    pub fn load_queries(&self) -> Vec<SavedQuery> {
        read(&self.dir.join("queries.json"))
            .and_then(|t| serde_json::from_str::<QueriesFile>(&t).ok())
            .map(|f| f.queries)
            .unwrap_or_default()
    }

    pub fn save_queries(&self, q: &[SavedQuery]) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(&QueriesFile {
            version: 1,
            queries: q.to_vec(),
        })
        .map_err(std::io::Error::other)?;
        write_private(&self.dir.join("queries.json"), text.as_bytes())
    }

    pub fn load_history(&self) -> Vec<crate::HistoryEntry> {
        read(&self.dir.join("history.json"))
            .and_then(|t| serde_json::from_str::<HistoryFile>(&t).ok())
            .map(|f| f.entries)
            .unwrap_or_default()
    }

    pub fn save_history(&self, entries: &[crate::HistoryEntry]) -> std::io::Result<()> {
        let text = serde_json::to_string(&HistoryFile {
            version: 1,
            entries: entries.to_vec(),
        })
        .map_err(std::io::Error::other)?;
        write_private(&self.dir.join("history.json"), text.as_bytes())
    }

    pub fn delete_history(&self) {
        let _ = std::fs::remove_file(self.dir.join("history.json"));
    }

    pub fn load_settings(&self) -> Settings {
        read(&self.dir.join("settings.json"))
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn load_update_prefs(&self) -> crate::UpdatePrefs {
        read(&self.dir.join("updates.json"))
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save_update_prefs(&self, p: &crate::UpdatePrefs) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(p).map_err(std::io::Error::other)?;
        write_private(&self.dir.join("updates.json"), text.as_bytes())
    }

    pub fn save_settings(&self, s: &Settings) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(s).map_err(std::io::Error::other)?;
        write_private(&self.dir.join("settings.json"), text.as_bytes())
    }
}

/// Keychain access; errors are text for the user.
pub mod keychain {
    use super::SERVICE;

    pub fn get(account: &str) -> Option<String> {
        keyring::Entry::new(SERVICE, account).ok()?.get_password().ok()
    }

    pub fn set(account: &str, password: &str) -> Result<(), String> {
        // Explain *why* no keychain is there (e.g. no Secret Service running under WSL).
        if let Err(e) = keyring::Entry::store_status() {
            return Err(e.to_string());
        }
        keyring::Entry::new(SERVICE, account)
            .and_then(|e| e.set_password(password))
            .map_err(|e| e.to_string())
    }

    pub fn delete(account: &str) {
        if let Ok(e) = keyring::Entry::new(SERVICE, account) {
            let _ = e.delete_credential();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbcraft_core::DbKind;

    #[test]
    fn connections_and_settings_survive_a_restart_without_demo_entries() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let store = Store::new(dir.path().to_path_buf());
        let real = ConnConfig::new(3, "Shop", DbKind::MariaDb, "db.example", "u");
        let mut demo = ConnConfig::new(4, "Demo", DbKind::MySql, "x", "u");
        demo.demo = Some("shop_live".into());
        store
            .save_connections(&[real.clone(), demo])
            .map_err(|e| e.to_string())?;
        assert_eq!(store.load_connections()?, vec![real]);
        let s = Settings {
            password_store: PasswordStore::Vault,
            keep_history: false,
        };
        store.save_settings(&s).map_err(|e| e.to_string())?;
        assert_eq!(store.load_settings(), s);
        let text = std::fs::read_to_string(dir.path().join("connections.json")).map_err(|e| e.to_string())?;
        assert!(!text.to_lowercase().contains("password\""), "no secrets in the file");
        Ok(())
    }

    #[test]
    fn a_damaged_connection_file_is_an_error_not_an_empty_list() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        std::fs::write(dir.path().join("connections.json"), "{not json").map_err(|e| e.to_string())?;
        std::fs::write(dir.path().join("settings.json"), "\u{0}").map_err(|e| e.to_string())?;
        let store = Store::new(dir.path().to_path_buf());
        assert!(store.load_connections().is_err());
        assert_eq!(store.load_settings(), Settings::default());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn config_files_are_private() -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cfg = dir.path().join("new/sub");
        let store = Store::new(cfg.clone());
        store.save_connections(&[]).map_err(|e| e.to_string())?;
        let mode = |p: &Path| std::fs::metadata(p).map(|m| m.permissions().mode() & 0o777).ok();
        assert_eq!(mode(&cfg.join("connections.json")), Some(0o600));
        assert_eq!(mode(&cfg), Some(0o700));
        Ok(())
    }
}
