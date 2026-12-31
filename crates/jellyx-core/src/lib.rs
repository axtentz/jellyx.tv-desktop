pub mod cache;
pub mod config;
pub mod error;
mod hash;
pub mod server;
pub mod storage;
pub mod types;

pub use cache::DiskLruCache;
pub use config::{PreferencesStore, PREFERENCES_KEY};
pub use error::CoreError;
pub use server::{
    classify_server_url, create_deterministic_offline_server_id, dedupe_server_urls,
    normalize_server_url, order_failover_urls, resolve_failover_server,
    select_server_failover_urls, FailoverResolution, NetworkClass,
};
pub use storage::FileKeyValueStore;
pub use types::{
    AppUpdateInfo, PlatformCapabilities, RamProfileTier, ServerRecord, ServerUser, UserPreferences,
};
