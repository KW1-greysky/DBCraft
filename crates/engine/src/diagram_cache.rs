//! The last state of each ER diagram and where the user put its boxes, so a diagram shows at
//! once while the database is read again.
//!
//! In memory for the session, and on disk only encrypted: `diagram-cache/<connection>/<name>`
//! in the config folder, with the [local key](crate::local_key). Without a key nothing is
//! written. Only what the diagram draws is kept: names, types and keys.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dbcraft_core::{ConnConfig, ConnId, DiagramData};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::Session;
use crate::local_key::{Key, hex, seal, unseal};
use crate::store;

const DIR: &str = "diagram-cache";
const MAGIC: &[u8] = b"DBCD1";
/// Largest cache file we read.
const MAX_FILE: u64 = 8 * 1024 * 1024;
/// Boxes further out than this are not a real layout.
pub(crate) const MAX_COORDINATE: f32 = 1_000_000.0;

/// Where a box was put.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub schema: String,
    pub table: String,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedDiagram {
    pub data: Arc<DiagramData>,
    /// Empty = arranged automatically.
    #[serde(default)]
    pub places: Vec<Place>,
    /// When `data` was read from the server.
    pub read_at: jiff::Timestamp,
}

/// (connection identity, database, schema)
type Slot = (String, String, String);

#[derive(Default)]
pub(crate) struct DiagramCache {
    memory: HashMap<Slot, CachedDiagram>,
}

fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().into()
}

/// Which server and login a diagram belongs to; `None` = never cached (demo).
pub(crate) fn identity(c: &ConnConfig) -> Option<String> {
    if c.demo.is_some() {
        return None;
    }
    let ssh = c.ssh.as_ref().map(|s| (&s.host, s.port, &s.user));
    let parts = serde_json::to_string(&(c.kind, &c.host, c.port, &c.user, &c.file, ssh)).ok()?;
    Some(hex(&digest(&[parts.as_bytes()])))
}

/// The file of a diagram: the name needs the key, so database names cannot be guessed from it.
fn file(dir: &Path, key: &Key, slot: &Slot) -> (PathBuf, Vec<u8>) {
    let name = hex(&digest(&[key.as_ref(), slot.1.as_bytes(), slot.2.as_bytes()]));
    let aad = format!("{}/{name}", slot.0).into_bytes();
    (dir.join(DIR).join(&slot.0).join(name), aad)
}

impl Session {
    fn diagram_slot(&self, conn: ConnId, db: &str, schema: &str) -> Option<Slot> {
        let ident = identity(self.conn(conn)?)?;
        Some((ident, db.to_string(), schema.to_string()))
    }

    /// The last known state of a diagram of an open connection.
    pub fn cached_diagram(&mut self, conn: ConnId, db: &str, schema: &str) -> Option<CachedDiagram> {
        // Without a login nothing of the schema is shown.
        if !self.is_open(conn) {
            return None;
        }
        let slot = self.diagram_slot(conn, db, schema)?;
        if let Some(hit) = self.diagrams.memory.get(&slot) {
            return Some(hit.clone());
        }
        let key = self.key()?;
        let (path, aad) = file(self.store.as_ref()?.dir(), &key, &slot);
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_FILE {
            return None;
        }
        let entry: CachedDiagram = serde_json::from_slice(&unseal(&key, MAGIC, &aad, &bytes)?).ok()?;
        self.diagrams.memory.insert(slot, entry.clone());
        Some(entry)
    }

    /// A diagram was read: remember it for the server it was asked from (`ident`).
    pub(crate) fn diagram_read(&mut self, conn: ConnId, ident: &str, db: &str, schema: &str, data: Arc<DiagramData>) {
        // The connection may point somewhere else by now.
        if self.diagram_slot(conn, db, schema).is_none_or(|s| s.0 != ident) {
            return;
        }
        let previous = self.cached_diagram(conn, db, schema);
        let unchanged = previous.as_ref().is_some_and(|p| p.data == data);
        let mut places = previous.map(|p| p.places).unwrap_or_default();
        let known: HashSet<(&str, &str)> = data
            .tables
            .iter()
            .map(|t| (t.schema.as_str(), t.name.as_str()))
            .collect();
        places.retain(|p| known.contains(&(p.schema.as_str(), p.table.as_str())));
        let slot = (ident.to_string(), db.to_string(), schema.to_string());
        let entry = CachedDiagram {
            data,
            places,
            read_at: jiff::Timestamp::now(),
        };
        self.diagrams.memory.insert(slot.clone(), entry);
        if !unchanged {
            self.write_diagram(&slot);
        }
    }

    /// Remember where the boxes are (empty = arrange again). Unknown tables are left out.
    pub(crate) fn place_diagram(&mut self, conn: ConnId, db: &str, schema: &str, mut places: Vec<Place>) {
        let Some(slot) = self.diagram_slot(conn, db, schema) else {
            return;
        };
        let Some(entry) = self.diagrams.memory.get_mut(&slot) else {
            return;
        };
        let known: HashSet<(&str, &str)> = entry
            .data
            .tables
            .iter()
            .map(|t| (t.schema.as_str(), t.name.as_str()))
            .collect();
        let fine = |v: f32| v.is_finite() && v.abs() <= MAX_COORDINATE;
        places.retain(|p| known.contains(&(p.schema.as_str(), p.table.as_str())) && fine(p.x) && fine(p.y));
        places.truncate(known.len());
        if entry.places != places {
            entry.places = places;
            self.write_diagram(&slot);
        }
    }

    /// Failing to write costs the next start a little time, nothing else.
    fn write_diagram(&mut self, slot: &Slot) {
        let Some(key) = self.key() else {
            return;
        };
        let (Some(store), Some(entry)) = (self.store.as_ref(), self.diagrams.memory.get(slot)) else {
            return;
        };
        let (path, aad) = file(store.dir(), &key, slot);
        let Ok(plain) = serde_json::to_vec(entry).map(Zeroizing::new) else {
            return;
        };
        if let Some(sealed) = seal(&key, MAGIC, &aad, &plain)
            && sealed.len() as u64 <= MAX_FILE
        {
            let _ = store::write_private(&path, &sealed);
        }
    }

    /// A connection was deleted or points elsewhere now: its diagrams go, unless another
    /// connection has the same server and login. Works with a locked vault.
    pub(crate) fn drop_diagrams(&mut self, before: &ConnConfig) {
        let Some(ident) = identity(before) else {
            return;
        };
        if self.conns.iter().any(|c| identity(c).as_ref() == Some(&ident)) {
            return;
        }
        self.diagrams.memory.retain(|k, _| k.0 != ident);
        if let Some(store) = &self.store {
            let _ = std::fs::remove_dir_all(store.dir().join(DIR).join(&ident));
        }
    }
}
