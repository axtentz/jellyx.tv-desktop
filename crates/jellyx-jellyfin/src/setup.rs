use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use parking_lot::RwLock;
use tokio::sync::Mutex;

use crate::client::{normalize_base_url, JellyfinClient};
use crate::dto::{AuthResult, JellyfinSystemInfo, ServerRecord, ServerUser};
use crate::error::JellyfinError;

pub const STORAGE_SERVERS_KEY: &str = "jellyx:setup:servers";
pub const STORAGE_CURRENT_SERVER_KEY: &str = "jellyx:setup:currentServerId";
pub const STORAGE_DEFAULT_SEEDED_KEY: &str = "jellyx:setup:defaultServerSeeded";
pub const DEFAULT_SERVER_DISPLAY_NAME: &str = "Jellyx.tv";

/// Minimal string key-value storage trait so `jellyx-core::FileKeyValueStore`
/// can plug straight in without creating a tight compile-time dependency.
pub trait StringKvStore: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
    fn set(&self, key: &str, value: &str);
    fn remove(&self, key: &str);
}

#[derive(Default)]
pub struct MemoryKvStore {
    inner: RwLock<HashMap<String, String>>,
}

impl MemoryKvStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl StringKvStore for MemoryKvStore {
    fn get(&self, key: &str) -> Option<String> {
        self.inner.read().get(key).cloned()
    }

    fn set(&self, key: &str, value: &str) {
        self.inner
            .write()
            .insert(key.to_string(), value.to_string());
    }

    fn remove(&self, key: &str) {
        self.inner.write().remove(key);
    }
}

#[derive(Debug, Clone, Default)]
pub struct SetupConfig {
    pub default_server_url: Option<String>,
    pub fallback_server_url: Option<String>,
    pub default_server_name: Option<String>,
}

pub struct SetupRepository {
    client: JellyfinClient,
    store: Arc<dyn StringKvStore>,
    config: SetupConfig,
    seed_lock: Mutex<()>,
}

impl SetupRepository {
    pub fn new(
        client: JellyfinClient,
        store: Arc<dyn StringKvStore>,
        config: SetupConfig,
    ) -> Self {
        Self {
            client,
            store,
            config,
            seed_lock: Mutex::new(()),
        }
    }

    pub fn get_servers(&self) -> Vec<ServerRecord> {
        let Some(raw) = self.store.get(STORAGE_SERVERS_KEY) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<ServerRecord>>(&raw).unwrap_or_default()
    }

    fn save_servers(&self, servers: &[ServerRecord]) {
        if let Ok(json) = serde_json::to_string(servers) {
            self.store.set(STORAGE_SERVERS_KEY, &json);
        }
    }

    pub fn get_current_server_id(&self) -> Option<String> {
        self.store.get(STORAGE_CURRENT_SERVER_KEY)
    }

    pub fn get_current_server(&self) -> Option<ServerRecord> {
        let current_id = self.get_current_server_id()?;
        self.get_servers()
            .into_iter()
            .find(|s| s.server_id == current_id)
    }

    pub fn set_current_server(&self, server_id: &str) -> Option<ServerRecord> {
        let target = self
            .get_servers()
            .into_iter()
            .find(|s| s.server_id == server_id)?;

        self.store.set(STORAGE_CURRENT_SERVER_KEY, &target.server_id);
        self.client.set_base_url(&target.active_address);
        if let Some(user) = &target.user {
            self.client
                .set_auth(Some(user.access_token.clone()), Some(user.id.clone()));
        } else {
            self.client.set_auth(None, None);
        }
        Some(target)
    }

    pub fn remove_server(&self, server_id: &str) {
        let filtered: Vec<ServerRecord> = self
            .get_servers()
            .into_iter()
            .filter(|s| s.server_id != server_id)
            .collect();
        self.save_servers(&filtered);

        if self.get_current_server_id().as_deref() == Some(server_id) {
            if let Some(next) = filtered.first() {
                self.set_current_server(&next.server_id);
            } else {
                self.store.remove(STORAGE_CURRENT_SERVER_KEY);
                self.client.set_auth(None, None);
            }
        }
    }

    /// Clears persisted user credentials from the target/current server while preserving
    /// the server record and its configured addresses.
    pub fn clear_user_credentials(&self, server_id: Option<&str>) {
        let target_id = server_id
            .map(str::to_string)
            .or_else(|| self.get_current_server_id());

        let Some(target_id) = target_id else {
            self.client.set_auth(None, None);
            return;
        };

        let mut servers = self.get_servers();
        let mut changed = false;
        for srv in &mut servers {
            if srv.server_id == target_id && srv.user.is_some() {
                srv.user = None;
                changed = true;
            }
        }
        if changed {
            self.save_servers(&servers);
        }
        self.client.set_auth(None, None);
    }

    /// Auto-seeds the pre-configured primary & fallback server URLs once.
    /// Performs automatic failover from primary -> fallback; if both fail,
    /// stores a deterministic RFC 4122 UUIDv3 placeholder server record.
    pub async fn seed_default_server(&self) -> bool {
        let _guard = self.seed_lock.lock().await;

        if self.store.get(STORAGE_DEFAULT_SEEDED_KEY).as_deref() == Some("true") {
            return false;
        }

        let urls = unique_urls(&[
            self.config.default_server_url.as_deref(),
            self.config.fallback_server_url.as_deref(),
        ]);
        if urls.is_empty() {
            return false;
        }

        if !self.get_servers().is_empty() {
            self.store.set(STORAGE_DEFAULT_SEEDED_KEY, "true");
            return false;
        }

        let default_name = self
            .config
            .default_server_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SERVER_DISPLAY_NAME)
            .to_string();

        let mut resolved_info: Option<JellyfinSystemInfo> = None;
        let mut active_url: Option<String> = None;

        for candidate in &urls {
            if let Ok(info) = self.client.get_public_system_info(Some(candidate)).await {
                if !info.id.is_empty() {
                    resolved_info = Some(info);
                    active_url = Some(candidate.clone());
                    break;
                }
            }
        }

        let primary_url = urls[0].clone();
        let record = match resolved_info {
            Some(info) => ServerRecord {
                server_id: info.id,
                name: if info.server_name.is_empty() {
                    default_name
                } else {
                    info.server_name
                },
                addresses: urls,
                active_address: active_url.unwrap_or(primary_url),
                is_offline_placeholder: false,
                user: None,
            },
            None => ServerRecord {
                server_id: build_deterministic_offline_server_id(&primary_url),
                name: default_name,
                addresses: urls,
                active_address: primary_url,
                is_offline_placeholder: true,
                user: None,
            },
        };

        self.save_servers(std::slice::from_ref(&record));
        self.store
            .set(STORAGE_CURRENT_SERVER_KEY, &record.server_id);
        self.store.set(STORAGE_DEFAULT_SEEDED_KEY, "true");
        self.client.set_base_url(&record.active_address);
        true
    }

    /// Adds or updates a server by probing one or more candidate URLs with failover.
    pub async fn add_server(
        &self,
        candidate_urls: &[String],
    ) -> Result<ServerRecord, JellyfinError> {
        let refs: Vec<Option<&str>> = candidate_urls.iter().map(|s| Some(s.as_str())).collect();
        let urls = unique_urls(&refs);
        if urls.is_empty() {
            return Err(JellyfinError::Other(
                "Server URL cannot be empty.".to_string(),
            ));
        }

        let mut resolved_info: Option<JellyfinSystemInfo> = None;
        let mut active_url: Option<String> = None;
        let mut last_error: Option<JellyfinError> = None;

        for url in &urls {
            match self.client.get_public_system_info(Some(url)).await {
                Ok(info) if !info.id.is_empty() => {
                    resolved_info = Some(info);
                    active_url = Some(url.clone());
                    break;
                }
                Ok(_) => {}
                Err(err) => {
                    last_error = Some(err);
                }
            }
        }

        let (info, active_url) = match (resolved_info, active_url) {
            (Some(info), Some(url)) => (info, url),
            _ => {
                return Err(last_error.unwrap_or_else(|| {
                    JellyfinError::Network(
                        "Unable to reach Jellyfin server at provided URL(s).".to_string(),
                    )
                }));
            }
        };

        let mut servers = self.get_servers();
        let existing_idx = servers.iter().position(|s| s.server_id == info.id);
        let existing = existing_idx.map(|i| servers[i].clone());

        let record = ServerRecord {
            server_id: info.id,
            name: if !info.server_name.is_empty() {
                info.server_name
            } else {
                existing
                    .as_ref()
                    .map(|e| e.name.clone())
                    .unwrap_or_else(|| DEFAULT_SERVER_DISPLAY_NAME.to_string())
            },
            addresses: merge_addresses(
                existing
                    .as_ref()
                    .map(|e| e.addresses.as_slice())
                    .unwrap_or(&[]),
                &urls,
            ),
            active_address: active_url,
            is_offline_placeholder: false,
            user: existing.and_then(|e| e.user),
        };

        if let Some(idx) = existing_idx {
            servers[idx] = record.clone();
        } else {
            servers.push(record.clone());
        }

        self.save_servers(&servers);
        self.store
            .set(STORAGE_CURRENT_SERVER_KEY, &record.server_id);
        self.client.set_base_url(&record.active_address);
        Ok(record)
    }

    /// Connects to a stored server using failover across its configured addresses.
    /// Automatically reconciles an offline placeholder ID when a server responds.
    pub async fn connect_with_failover(
        &self,
        server_id: Option<&str>,
    ) -> Result<ServerRecord, JellyfinError> {
        let target = match server_id {
            Some(id) => self.get_servers().into_iter().find(|s| s.server_id == id),
            None => self.get_current_server(),
        }
        .ok_or_else(|| {
            JellyfinError::Other("No server configured for failover connection.".to_string())
        })?;

        let mut candidate_refs = Vec::with_capacity(target.addresses.len() + 1);
        candidate_refs.push(Some(target.active_address.as_str()));
        for addr in &target.addresses {
            candidate_refs.push(Some(addr.as_str()));
        }
        let candidates = unique_urls(&candidate_refs);

        let mut resolved_info: Option<JellyfinSystemInfo> = None;
        let mut working_url: Option<String> = None;
        let mut last_error: Option<JellyfinError> = None;

        for candidate in &candidates {
            match self.client.get_public_system_info(Some(candidate)).await {
                Ok(info) if !info.id.is_empty() => {
                    resolved_info = Some(info);
                    working_url = Some(candidate.clone());
                    break;
                }
                Ok(_) => {}
                Err(err) => {
                    last_error = Some(err);
                }
            }
        }

        let (info, working_url) = match (resolved_info, working_url) {
            (Some(info), Some(url)) => (info, url),
            _ => {
                return Err(last_error.unwrap_or_else(|| {
                    JellyfinError::Network("All configured server addresses failed.".to_string())
                }));
            }
        };

        let name = if info.server_name.is_empty() {
            target.name
        } else {
            info.server_name
        };

        let updated =
            self.reconcile_server_identity(&target.server_id, &info.id, name, working_url, candidates, None);
        self.client.set_base_url(&updated.active_address);
        if let Some(user) = &updated.user {
            self.client
                .set_auth(Some(user.access_token.clone()), Some(user.id.clone()));
        }
        Ok(updated)
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<ServerRecord, JellyfinError> {
        let auth = self.client.authenticate_by_name(username, password).await?;
        Ok(self.reconcile_auth_result(&auth))
    }

    pub async fn login_with_quick_connect(
        &self,
        secret: &str,
    ) -> Result<ServerRecord, JellyfinError> {
        let auth = self.client.authenticate_with_quick_connect(secret).await?;
        Ok(self.reconcile_auth_result(&auth))
    }

    pub fn reconcile_auth_result(&self, auth: &AuthResult) -> ServerRecord {
        let current = self.get_current_server();
        let client_base = self.client.base_url();
        let active_address = if !client_base.is_empty() {
            normalize_base_url(&client_base)
        } else {
            current
                .as_ref()
                .map(|c| normalize_base_url(&c.active_address))
                .unwrap_or_default()
        };

        let additions = if active_address.is_empty() {
            Vec::new()
        } else {
            vec![active_address.clone()]
        };

        let merged_addrs = merge_addresses(
            current
                .as_ref()
                .map(|c| c.addresses.as_slice())
                .unwrap_or(&[]),
            &additions,
        );

        let name = current
            .as_ref()
            .map(|c| c.name.clone())
            .or_else(|| self.config.default_server_name.clone())
            .unwrap_or_else(|| DEFAULT_SERVER_DISPLAY_NAME.to_string());

        let source_id = current
            .as_ref()
            .map(|c| c.server_id.as_str())
            .unwrap_or(auth.server_id.as_str());

        let updated = self.reconcile_server_identity(
            source_id,
            &auth.server_id,
            name,
            active_address,
            merged_addrs,
            Some(ServerUser {
                id: auth.user.id.clone(),
                name: auth.user.name.clone(),
                access_token: auth.access_token.clone(),
            }),
        );

        self.client
            .set_auth(Some(auth.access_token.clone()), Some(auth.user.id.clone()));
        if !updated.active_address.is_empty() {
            self.client.set_base_url(&updated.active_address);
        }
        updated
    }

    fn reconcile_server_identity(
        &self,
        source_server_id: &str,
        real_server_id: &str,
        name: String,
        active_address: String,
        addresses: Vec<String>,
        user: Option<ServerUser>,
    ) -> ServerRecord {
        let servers = self.get_servers();
        let source_record = servers.iter().find(|s| s.server_id == source_server_id);
        let existing_real = servers.iter().find(|s| s.server_id == real_server_id);

        let base_merged = merge_addresses(
            existing_real
                .map(|s| s.addresses.as_slice())
                .unwrap_or(&[]),
            source_record
                .map(|s| s.addresses.as_slice())
                .unwrap_or(&[]),
        );
        let merged_addresses = merge_addresses(&base_merged, &addresses);

        let final_name = if !name.is_empty() {
            name
        } else if let Some(r) = existing_real {
            r.name.clone()
        } else if let Some(s) = source_record {
            s.name.clone()
        } else {
            DEFAULT_SERVER_DISPLAY_NAME.to_string()
        };

        let final_active = if !active_address.is_empty() {
            active_address
        } else if let Some(r) = existing_real {
            r.active_address.clone()
        } else {
            merged_addresses.first().cloned().unwrap_or_default()
        };

        let final_user = user
            .or_else(|| existing_real.and_then(|s| s.user.clone()))
            .or_else(|| source_record.and_then(|s| s.user.clone()));

        let reconciled = ServerRecord {
            server_id: real_server_id.to_string(),
            name: final_name,
            addresses: merged_addresses,
            active_address: final_active,
            is_offline_placeholder: false,
            user: final_user,
        };

        let mut next_servers: Vec<ServerRecord> = servers
            .into_iter()
            .filter(|s| s.server_id != source_server_id && s.server_id != real_server_id)
            .collect();
        next_servers.push(reconciled.clone());

        self.save_servers(&next_servers);
        self.store
            .set(STORAGE_CURRENT_SERVER_KEY, real_server_id);
        reconciled
    }
}

fn unique_urls(urls: &[Option<&str>]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in urls.iter().flatten() {
        let normalized = normalize_base_url(raw);
        if !normalized.is_empty() && seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }
    out
}

fn merge_addresses(existing: &[String], additions: &[String]) -> Vec<String> {
    let refs: Vec<Option<&str>> = existing
        .iter()
        .chain(additions.iter())
        .map(|s| Some(s.as_str()))
        .collect();
    unique_urls(&refs)
}

/// Generates a deterministic RFC 4122 UUIDv3 offline placeholder ID matching
/// `UUID.nameUUIDFromBytes("jellyx-seed:<normalizedUrl>")` across Kotlin and TypeScript.
pub fn build_deterministic_offline_server_id(primary_url: &str) -> String {
    let normalized = normalize_base_url(primary_url);
    let seed = format!("jellyx-seed:{normalized}");
    let mut digest = md5_digest(seed.as_bytes());
    digest[6] = (digest[6] & 0x0f) | 0x30; // version 3
    digest[8] = (digest[8] & 0x3f) | 0x80; // IETF variant

    uuid::Uuid::from_bytes(digest).to_string()
}

/// Minimal pure-Rust RFC 1321 MD5 implementation (used solely for UUIDv3 deterministic IDs).
fn md5_digest(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
        0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
        0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
        0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
        0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let start = i * 4;
            *word = u32::from_le_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }

        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;

        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}
