use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::CoreError;
use crate::hash::{hex_encode, md5_bytes};
use crate::storage::{atomic_write, current_time_ms};

const INDEX_FILE: &str = "_index.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheEntryMeta {
    file_name: String,
    size_bytes: u64,
    last_accessed_ms: u64,
    access_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<u64>,
}

impl CacheEntryMeta {
    fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms.is_some_and(|exp| now_ms >= exp)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheIndex {
    next_seq: u64,
    entries: HashMap<String, CacheEntryMeta>,
}

impl CacheIndex {
    fn total_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.size_bytes).sum()
    }

    fn next_access_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_seq
    }
}

fn entry_file_name(key: &str) -> String {
    let digest = md5_bytes(key.as_bytes());
    format!("{}.bin", hex_encode(&digest))
}

/// Disk-backed LRU cache with configurable byte limit and optional TTL expiration.
pub struct DiskLruCache {
    dir: PathBuf,
    max_bytes: u64,
    default_ttl_ms: Option<u64>,
    index: Mutex<CacheIndex>,
}

impl DiskLruCache {
    /// Opens the default metadata cache under `<cache_dir>/jellyxtv-desktop/metadata`.
    pub fn open_default(max_bytes: u64, default_ttl_ms: Option<u64>) -> Result<Self, CoreError> {
        let base = dirs::cache_dir().ok_or(CoreError::MissingDirectory("cache_dir"))?;
        Self::new(
            base.join("jellyxtv-desktop").join("metadata"),
            max_bytes,
            default_ttl_ms,
        )
    }

    /// Creates or opens a disk LRU cache at `dir`.
    pub fn new(
        dir: PathBuf,
        max_bytes: u64,
        default_ttl_ms: Option<u64>,
    ) -> Result<Self, CoreError> {
        fs::create_dir_all(&dir)?;
        let index_path = dir.join(INDEX_FILE);
        let mut index = if index_path.exists() {
            match fs::read_to_string(&index_path) {
                Ok(raw) if !raw.trim().is_empty() => {
                    match serde_json::from_str::<CacheIndex>(&raw) {
                        Ok(idx) => idx,
                        Err(err) => {
                            warn!(
                                path = %index_path.display(),
                                error = %err,
                                "Corrupt disk cache index; resetting"
                            );
                            CacheIndex::default()
                        }
                    }
                }
                Ok(_) => CacheIndex::default(),
                Err(err) => return Err(CoreError::Io(err)),
            }
        } else {
            CacheIndex::default()
        };

        // Drop entries whose backing files disappeared externally.
        index
            .entries
            .retain(|_, meta| is_safe_cache_filename(&meta.file_name) && dir.join(&meta.file_name).exists());

        Ok(Self {
            dir,
            max_bytes,
            default_ttl_ms,
            index: Mutex::new(index),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn total_bytes(&self) -> u64 {
        self.index.lock().total_bytes()
    }

    pub fn len(&self) -> usize {
        self.index.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn persist_index(&self, index: &CacheIndex) -> Result<(), CoreError> {
        let bytes = serde_json::to_vec(index)?;
        atomic_write(&self.dir.join(INDEX_FILE), &bytes)
    }

    fn remove_file_best_effort(&self, file_name: &str) {
        if is_safe_cache_filename(file_name) {
            let _ = fs::remove_file(self.dir.join(file_name));
        }
    }

    fn prune_expired_locked(&self, index: &mut CacheIndex, now_ms: u64) -> usize {
        let expired_keys: Vec<String> = index
            .entries
            .iter()
            .filter(|(_, meta)| meta.is_expired(now_ms))
            .map(|(k, _)| k.clone())
            .collect();

        for key in &expired_keys {
            if let Some(meta) = index.entries.remove(key) {
                self.remove_file_best_effort(&meta.file_name);
            }
        }
        expired_keys.len()
    }

    fn evict_over_limit_locked(&self, index: &mut CacheIndex) {
        while index.total_bytes() > self.max_bytes {
            let victim = index
                .entries
                .iter()
                .min_by_key(|(_, meta)| (meta.last_accessed_ms, meta.access_seq))
                .map(|(k, _)| k.clone());

            match victim {
                Some(key) => {
                    if let Some(meta) = index.entries.remove(&key) {
                        self.remove_file_best_effort(&meta.file_name);
                    }
                }
                None => break,
            }
        }
    }

    pub fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>, CoreError> {
        let now = current_time_ms();
        let mut index = self.index.lock();

        let (file_name, expired) = match index.entries.get(key) {
            Some(meta) => (meta.file_name.clone(), meta.is_expired(now)),
            None => return Ok(None),
        };

        if expired {
            index.entries.remove(key);
            self.remove_file_best_effort(&file_name);
            let _ = self.persist_index(&index);
            return Ok(None);
        }

        if !is_safe_cache_filename(&file_name) {
            index.entries.remove(key);
            let _ = self.persist_index(&index);
            return Ok(None);
        }

        let path = self.dir.join(&file_name);
        let data = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                index.entries.remove(key);
                let _ = self.persist_index(&index);
                return Ok(None);
            }
            Err(err) => return Err(CoreError::Io(err)),
        };

        let seq = index.next_access_seq();
        if let Some(meta) = index.entries.get_mut(key) {
            meta.last_accessed_ms = now;
            meta.access_seq = seq;
        }
        let _ = self.persist_index(&index);
        Ok(Some(data))
    }

    pub fn put_bytes(
        &self,
        key: &str,
        data: &[u8],
        ttl_ms: Option<u64>,
    ) -> Result<(), CoreError> {
        let size = data.len() as u64;
        let now = current_time_ms();
        let mut index = self.index.lock();

        // Remove previous entry for the same key first.
        if let Some(old) = index.entries.remove(key) {
            self.remove_file_best_effort(&old.file_name);
        }

        if size > self.max_bytes {
            let _ = self.persist_index(&index);
            return Ok(());
        }

        let file_name = entry_file_name(key);
        let path = self.dir.join(&file_name);
        atomic_write(&path, data)?;

        let effective_ttl = ttl_ms.or(self.default_ttl_ms);
        let expires_at_ms = effective_ttl.map(|ttl| now.saturating_add(ttl));
        let seq = index.next_access_seq();

        index.entries.insert(
            key.to_string(),
            CacheEntryMeta {
                file_name,
                size_bytes: size,
                last_accessed_ms: now,
                access_seq: seq,
                expires_at_ms,
            },
        );

        self.prune_expired_locked(&mut index, now);
        self.evict_over_limit_locked(&mut index);
        self.persist_index(&index)
    }

    pub fn get_json<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, CoreError> {
        match self.get_bytes(key)? {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }

    pub fn put_json<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        ttl_ms: Option<u64>,
    ) -> Result<(), CoreError> {
        let bytes = serde_json::to_vec(value)?;
        self.put_bytes(key, &bytes, ttl_ms)
    }

    pub fn remove(&self, key: &str) -> Result<(), CoreError> {
        let mut index = self.index.lock();
        if let Some(meta) = index.entries.remove(key) {
            self.remove_file_best_effort(&meta.file_name);
            self.persist_index(&index)?;
        }
        Ok(())
    }

    pub fn clear(&self) -> Result<(), CoreError> {
        let mut index = self.index.lock();
        for meta in index.entries.values() {
            self.remove_file_best_effort(&meta.file_name);
        }
        index.entries.clear();
        self.persist_index(&index)
    }

    pub fn prune_expired(&self) -> Result<usize, CoreError> {
        let now = current_time_ms();
        let mut index = self.index.lock();
        let removed = self.prune_expired_locked(&mut index, now);
        if removed > 0 {
            self.persist_index(&index)?;
        }
        Ok(removed)
    }
}

fn is_safe_cache_filename(name: &str) -> bool {
    !name.is_empty()
        && name.ends_with(".bin")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;
    use uuid::Uuid;

    fn temp_cache_dir() -> PathBuf {
        std::env::temp_dir().join(format!("jellyx-core-cache-{}", Uuid::new_v4()))
    }

    #[test]
    fn put_get_json_and_reload() {
        let dir = temp_cache_dir();
        let cache = DiskLruCache::new(dir.clone(), 4096, None).unwrap();

        let payload = serde_json::json!({ "imdbRating": 8.6, "tmdbPercentage": 84 });
        cache.put_json("ratings:tt123", &payload, None).unwrap();

        let reopened = DiskLruCache::new(dir.clone(), 4096, None).unwrap();
        let loaded: Option<serde_json::Value> = reopened.get_json("ratings:tt123").unwrap();
        assert_eq!(loaded, Some(payload));
        assert_eq!(reopened.len(), 1);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn evicts_least_recently_used_when_over_budget() {
        let dir = temp_cache_dir();
        let cache = DiskLruCache::new(dir.clone(), 10, None).unwrap();

        cache.put_bytes("a", b"1234", None).unwrap();
        cache.put_bytes("b", b"5678", None).unwrap();
        // Touch "a" so "b" becomes LRU.
        assert_eq!(cache.get_bytes("a").unwrap().as_deref(), Some(&b"1234"[..]));

        cache.put_bytes("c", b"9012", None).unwrap();

        assert!(cache.total_bytes() <= 10);
        assert!(cache.get_bytes("b").unwrap().is_none());
        assert_eq!(cache.get_bytes("a").unwrap().as_deref(), Some(&b"1234"[..]));
        assert_eq!(cache.get_bytes("c").unwrap().as_deref(), Some(&b"9012"[..]));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn oversized_entry_is_skipped_and_respects_budget() {
        let dir = temp_cache_dir();
        let cache = DiskLruCache::new(dir.clone(), 8, None).unwrap();

        cache.put_bytes("small", b"abcd", None).unwrap();
        cache.put_bytes("huge", b"0123456789", None).unwrap();

        assert_eq!(cache.get_bytes("huge").unwrap(), None);
        assert_eq!(cache.get_bytes("small").unwrap().as_deref(), Some(&b"abcd"[..]));
        assert!(cache.total_bytes() <= 8);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ttl_expiration_and_prune() {
        let dir = temp_cache_dir();
        let cache = DiskLruCache::new(dir.clone(), 1024, Some(25)).unwrap();

        cache.put_bytes("temp", b"data", None).unwrap();
        assert_eq!(cache.get_bytes("temp").unwrap().as_deref(), Some(&b"data"[..]));

        thread::sleep(Duration::from_millis(40));
        assert_eq!(cache.prune_expired().unwrap(), 1);
        assert!(cache.is_empty());

        let _ = fs::remove_dir_all(dir);
    }
}
