//! The query history and the saved queries on disk: `history.enc` and `queries.enc`,
//! encrypted with the [local key](crate::local_key).
//!
//! The plain `history.json`/`queries.json` of older versions (also written again after a way
//! back to one) are taken over and then removed. Without a password store on this computer
//! they stay plain, as before. Nothing is ever overwritten that could not be read.

use std::io::Read;
use std::path::{Path, PathBuf};

use dbcraft_i18n::{tr, trf};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::local_key::{Key, seal, unseal};
use crate::store::{self, SavedQuery};
use crate::{Event, HistoryEntry, LogKind, Session};

const MAGIC: &[u8] = b"DBCE1";
/// Largest file we read.
const MAX_FILE: u64 = 256 * 1024 * 1024;

/// Held while the files (or the key) are read and changed, against the CLI and a second window.
/// Never take it twice: the second time would wait for the first.
pub(crate) fn lock(dir: &Path) -> Option<std::fs::File> {
    std::fs::create_dir_all(dir).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("private.lock"))
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

/// One of the two lists and what its entries need to be merged.
pub(crate) trait Private: Serialize + DeserializeOwned + Clone {
    const NAME: &'static str;
    const FIELD: &'static str;
    /// Add what an older version wrote and `into` does not have yet.
    fn merge(into: &mut Vec<Self>, from: Vec<Self>);
}

impl Private for HistoryEntry {
    const NAME: &'static str = "history";
    const FIELD: &'static str = "entries";
    fn merge(into: &mut Vec<Self>, from: Vec<Self>) {
        for e in from {
            if !into.iter().any(|x| x.at == e.at && x.conn == e.conn && x.sql == e.sql) {
                into.push(e);
            }
        }
        into.sort_by_key(|e| e.at);
    }
}

impl Private for SavedQuery {
    const NAME: &'static str = "queries";
    const FIELD: &'static str = "queries";
    fn merge(into: &mut Vec<Self>, from: Vec<Self>) {
        for mut q in from {
            let same = |x: &Self| (x.conn, &x.name, &x.db, &x.sql) == (q.conn, &q.name, &q.db, &q.sql);
            if into.iter().any(same) {
                continue;
            }
            if into.iter().any(|x| x.id == q.id) {
                q.id = into.iter().map(|x| x.id).max().unwrap_or(0) + 1;
            }
            into.push(q);
        }
    }
}

fn json<T: Private>(list: &[T]) -> std::io::Result<Zeroizing<Vec<u8>>> {
    let mut file = serde_json::Map::new();
    file.insert("version".into(), 1.into());
    file.insert(T::FIELD.into(), serde_json::to_value(list)?);
    Ok(Zeroizing::new(serde_json::to_vec(&file)?))
}

fn parse<T: Private>(bytes: &[u8]) -> Option<Vec<T>> {
    let mut file: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(bytes).ok()?;
    serde_json::from_value(file.remove(T::FIELD)?).ok()
}

fn bytes(path: &Path) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(Vec::new());
    std::fs::File::open(path)
        .ok()?
        .take(MAX_FILE + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() as u64 <= MAX_FILE).then_some(out)
}

impl Session {
    fn private_paths<T: Private>(&self) -> Option<(PathBuf, PathBuf)> {
        let dir = self.store.as_ref()?.dir();
        Some((
            dir.join(format!("{}.enc", T::NAME)),
            dir.join(format!("{}.json", T::NAME)),
        ))
    }

    fn private_notice(&mut self, message: String) {
        self.log(0, LogKind::Error, message.clone());
        self.events.push(Event::Notice(message));
    }

    fn write_sealed<T: Private>(&self, key: &Key, path: &Path, list: &[T]) -> std::io::Result<()> {
        let sealed = seal(key, MAGIC, T::NAME.as_bytes(), &json(list)?)
            .ok_or_else(|| std::io::Error::other("encryption failed"))?;
        store::write_private(path, &sealed)
    }

    /// The local key, created under the lock if there is none yet.
    pub(crate) fn key(&mut self) -> Option<Key> {
        let _lock = lock(self.store.as_ref()?.dir())?;
        self.local_key.get()
    }

    /// Write and read back; only then a plain file that was taken over goes.
    fn keep<T: Private>(&mut self, key: &Key, enc: &Path, plain: &Path, list: &[T]) -> std::io::Result<()> {
        self.write_sealed(key, enc, list)?;
        if self.private_taken.contains(T::NAME) {
            let proven = bytes(enc)
                .and_then(|b| unseal(key, MAGIC, T::NAME.as_bytes(), &b))
                .is_some_and(|p| json(list).is_ok_and(|j| *j == *p));
            if proven && std::fs::remove_file(plain).is_ok() {
                self.private_taken.remove(T::NAME);
            }
        }
        Ok(())
    }

    /// Read a list; `store` must be set.
    pub(crate) fn read_private<T: Private>(&mut self) -> Vec<T> {
        let Some((enc, plain)) = self.private_paths::<T>() else {
            return Vec::new();
        };
        if !enc.exists() && !plain.exists() {
            return Vec::new();
        }
        let Some(_lock) = self.store.as_ref().and_then(|s| lock(s.dir())) else {
            self.private_blocked.insert(T::NAME);
            return Vec::new();
        };
        let old: Option<Vec<T>> = bytes(&plain).and_then(|b| parse(&b));
        let Some(key) = self.local_key.get() else {
            if enc.exists() {
                let message = tr(
                    "The key for your encrypted data is not available: history and saved queries are not shown or saved.",
                );
                self.private_notice(message.into());
            }
            return old.unwrap_or_default();
        };
        let mut list: Vec<T> = Vec::new();
        if enc.exists() {
            let Some(sealed) = bytes(&enc) else {
                // Not readable at all right now: leave everything as it is.
                self.private_blocked.insert(T::NAME);
                return old.unwrap_or_default();
            };
            match unseal(&key, MAGIC, T::NAME.as_bytes(), &sealed).and_then(|p| parse(&p)) {
                Some(found) => list = found,
                None => {
                    // Another key (moved computer) or damaged: keep the file aside.
                    let now = jiff::Timestamp::now().as_second();
                    let aside = enc.with_extension(format!("unreadable-{now}-{}", std::process::id()));
                    if aside.exists() || std::fs::rename(&enc, &aside).is_err() {
                        self.private_blocked.insert(T::NAME);
                        return old.unwrap_or_default();
                    }
                    let message = trf(
                        "A file could not be decrypted and was set aside: {path}",
                        &[("path", &aside.display().to_string())],
                    );
                    self.private_notice(message);
                }
            }
        }
        if let Some(old) = old {
            T::merge(&mut list, old);
            self.private_taken.insert(T::NAME);
            if !self.private_hold {
                // Failing now is tried again with the next change.
                let _ = self.keep(&key, &enc, &plain, &list);
            }
        }
        list
    }

    pub(crate) fn write_private_list<T: Private>(&mut self, list: &[T]) -> std::io::Result<()> {
        let Some((enc, plain)) = self.private_paths::<T>() else {
            return Ok(());
        };
        // A new version that has not proven to start yet changes nothing.
        if self.private_hold {
            return Ok(());
        }
        if self.private_blocked.contains(T::NAME) {
            return Err(std::io::Error::other(tr(
                "The existing file could not be read and is not overwritten",
            )));
        }
        let _lock = self
            .store
            .as_ref()
            .and_then(|s| lock(s.dir()))
            .ok_or_else(|| std::io::Error::other("private.lock"))?;
        match self.local_key.get() {
            Some(key) => self.keep(&key, &enc, &plain, list),
            None if enc.exists() => Err(std::io::Error::other(tr(
                "The key for your encrypted data is not available",
            ))),
            None => store::write_private(&plain, &json(list)?),
        }
    }

    /// The new version runs: write what was held back.
    pub fn release_private_data(&mut self) {
        if !std::mem::take(&mut self.private_hold) {
            return;
        }
        let saved = std::mem::take(&mut self.saved);
        if !saved.is_empty() {
            let _ = self.write_private_list(&saved);
        }
        self.saved = saved;
        self.history_dirty = !self.history.is_empty();
        self.flush_history(true);
    }

    /// Everything the history left in the config folder, also copies set aside.
    pub(crate) fn delete_history_files(&self) {
        let Some(dir) = self.store.as_ref().map(|s| s.dir()) else {
            return;
        };
        let _lock = lock(dir);
        for folder in [dir.to_path_buf(), dir.join("update-backup")] {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                if entry.file_name().to_string_lossy().starts_with("history.") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}
