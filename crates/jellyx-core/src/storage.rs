use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::CoreError;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEntry {
    value: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<u64>,
}

impl StoredEntry {
    fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms.is_some_and(|exp| now_ms >= exp)
    }
}

pub(crate) fn current_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data");
    let tmp_path = path.with_file_name(format!("{file_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        let _ = file.sync_all();
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }

    Ok(())
}

/// Thread-safe JSON-backed key-value store with atomic writes and optional per-entry TTL.
pub struct FileKeyValueStore {
    path: PathBuf,
    entries: RwLock<HashMap<String, StoredEntry>>,
}

impl FileKeyValueStore {
    /// Opens the default store at `<data_local_dir>/jellyxtv-desktop/store.json`.
    pub fn open_default() -> Result<Self, CoreError> {
        let base = dirs::data_local_dir()
            .ok_or(CoreError::MissingDirectory("data_local_dir"))?;
        Self::with_path(base.join("jellyxtv-desktop").join("store.json"))
    }

    /// Opens or initializes a store backed by the given JSON file path.
    pub fn with_path(path: PathBuf) -> Result<Self, CoreError> {
        let entries = if path.exists() {
            match fs::read_to_string(&path) {
                Ok(raw) if !raw.trim().is_empty() => {
                    match serde_json::from_str::<HashMap<String, StoredEntry>>(&raw) {
                        Ok(map) => map,
                        Err(err) => {
                            warn!(
                                path = %path.display(),
                                error = %err,
                                "Corrupt store.json; starting with empty map"
                            );
                            HashMap::new()
                        }
                    }
                }
                Ok(_) => HashMap::new(),
                Err(err) => return Err(CoreError::Io(err)),
            }
        } else {
            HashMap::new()
        };

        Ok(Self {
            path,
            entries: RwLock::new(entries),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn persist_locked(&self, map: &HashMap<String, StoredEntry>) -> Result<(), CoreError> {
        let payload = serde_json::to_vec_pretty(map)?;
        atomic_write(&self.path, &payload)
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, CoreError> {
        let now = current_time_ms();
        let (value_opt, needs_prune) = {
            let guard = self.entries.read();
            match guard.get(key) {
                Some(entry) if entry.is_expired(now) => (None, true),
                Some(entry) => (Some(entry.value.clone()), false),
                None => (None, false),
            }
        };

        if needs_prune {
            let mut guard = self.entries.write();
            if guard.get(key).is_some_and(|e| e.is_expired(now)) {
                guard.remove(key);
                if let Err(err) = self.persist_locked(&guard) {
                    warn!(key = key, error = %err, "Failed to persist expired key removal");
                }
            }
            return Ok(None);
        }

        match value_opt {
            Some(val) => Ok(Some(serde_json::from_value(val)?)),
            None => Ok(None),
        }
    }

    pub fn set<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        ttl_ms: Option<u64>,
    ) -> Result<(), CoreError> {
        let json_value = serde_json::to_value(value)?;
        let expires_at_ms = ttl_ms.map(|ttl| current_time_ms().saturating_add(ttl));
        let entry = StoredEntry {
            value: json_value,
            expires_at_ms,
        };

        let mut guard = self.entries.write();
        guard.insert(key.to_string(), entry);
        self.persist_locked(&guard)
    }

    pub fn remove(&self, key: &str) -> Result<(), CoreError> {
        let mut guard = self.entries.write();
        if guard.remove(key).is_some() {
            self.persist_locked(&guard)?;
        }
        Ok(())
    }

    pub fn clear(&self) -> Result<(), CoreError> {
        let mut guard = self.entries.write();
        guard.clear();
        self.persist_locked(&guard)
    }

    pub fn get_string(&self, key: &str) -> Result<Option<String>, CoreError> {
        self.get::<String>(key)
    }

    pub fn set_string(&self, key: &str, value: &str, ttl_ms: Option<u64>) -> Result<(), CoreError> {
        self.set(key, &value, ttl_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;
    use uuid::Uuid;

    fn temp_store_path() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("jellyx-core-store-{}", Uuid::new_v4()));
        let path = dir.join("store.json");
        (dir, path)
    }

    #[test]
    fn set_get_remove_clear_and_reload() {
        let (dir, path) = temp_store_path();
        let store = FileKeyValueStore::with_path(path.clone()).unwrap();

        store.set_string("token", "abc123", None).unwrap();
        store.set("count", &42u32, None).unwrap();

        assert_eq!(store.get_string("token").unwrap().as_deref(), Some("abc123"));
        assert_eq!(store.get::<u32>("count").unwrap(), Some(42));

        // Reload from disk verifies atomic persistence
        let reloaded = FileKeyValueStore::with_path(path).unwrap();
        assert_eq!(
            reloaded.get_string("token").unwrap().as_deref(),
            Some("abc123")
        );
        assert_eq!(reloaded.get::<u32>("count").unwrap(), Some(42));

        reloaded.remove("token").unwrap();
        assert_eq!(reloaded.get_string("token").unwrap(), None);

        reloaded.clear().unwrap();
        assert_eq!(reloaded.get::<u32>("count").unwrap(), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ttl_expiration_removes_stale_entry() {
        let (dir, path) = temp_store_path();
        let store = FileKeyValueStore::with_path(path).unwrap();

        store.set_string("ephemeral", "value", Some(25)).unwrap();
        assert_eq!(
            store.get_string("ephemeral").unwrap().as_deref(),
            Some("value")
        );

        thread::sleep(Duration::from_millis(40));
        assert_eq!(store.get_string("ephemeral").unwrap(), None);

        // Zero TTL expires immediately
        store.set_string("instant", "gone", Some(0)).unwrap();
        assert_eq!(store.get_string("instant").unwrap(), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_store_file_recovers_empty() {
        let (dir, path) = temp_store_path();
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "{not valid json").unwrap();

        let store = FileKeyValueStore::with_path(path).unwrap();
        assert_eq!(store.get_string("anything").unwrap(), None);
        store.set_string("ok", "yes", None).unwrap();
        assert_eq!(store.get_string("ok").unwrap().as_deref(), Some("yes"));

        let _ = fs::remove_dir_all(dir);
    }
}
