use std::sync::Arc;

use serde_json::{Map, Value};
use tracing::warn;

use crate::error::CoreError;
use crate::storage::FileKeyValueStore;
use crate::types::UserPreferences;

pub const PREFERENCES_KEY: &str = "jellyx:prefs:v1";

const VALID_THEME_MODES: &[&str] = &["dark", "light"];
const VALID_ACCENTS: &[&str] = &["jellyfin", "netflix", "emerald", "purple", "amber"];
const VALID_SUBTITLE_MODES: &[&str] = &["auto", "vtt_lite", "native", "jassub", "text", "off"];
const VALID_SORT_ORDERS: &[&str] = &["Ascending", "Descending"];

/// Persisted user preferences wrapper backed by `FileKeyValueStore` under `jellyx:prefs:v1`.
pub struct PreferencesStore {
    store: Arc<FileKeyValueStore>,
}

impl PreferencesStore {
    pub fn new(store: Arc<FileKeyValueStore>) -> Self {
        Self { store }
    }

    pub fn load(&self) -> UserPreferences {
        let raw = match self.store.get::<Value>(PREFERENCES_KEY) {
            Ok(Some(value)) => value,
            Ok(None) => return UserPreferences::default(),
            Err(err) => {
                warn!(error = %err, "Failed to read preferences; using defaults");
                return UserPreferences::default();
            }
        };

        let mut base = match serde_json::to_value(UserPreferences::default()) {
            Ok(Value::Object(map)) => map,
            _ => return UserPreferences::default(),
        };

        if let Value::Object(patch) = raw {
            merge_known_fields(&mut base, &patch);
        }

        match serde_json::from_value::<UserPreferences>(Value::Object(base)) {
            Ok(prefs) => sanitize_preferences(prefs),
            Err(err) => {
                warn!(error = %err, "Invalid persisted preferences; using defaults");
                UserPreferences::default()
            }
        }
    }

    pub fn save(&self, patch: Value) -> Result<UserPreferences, CoreError> {
        let patch_obj = match patch {
            Value::Object(map) => map,
            _ => {
                return Err(CoreError::InvalidPreferences(
                    "patch must be a JSON object".to_string(),
                ));
            }
        };

        let current = self.load();
        let mut merged = match serde_json::to_value(current)? {
            Value::Object(map) => map,
            _ => Map::new(),
        };

        merge_known_fields(&mut merged, &patch_obj);

        let updated = sanitize_preferences(serde_json::from_value(Value::Object(merged))?);
        self.store.set(PREFERENCES_KEY, &updated, None)?;
        Ok(updated)
    }
}

fn merge_known_fields(target: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (key, value) in patch {
        if target.contains_key(key) && !value.is_null() {
            target.insert(key.clone(), value.clone());
        }
    }
}

fn sanitize_preferences(mut prefs: UserPreferences) -> UserPreferences {
    let defaults = UserPreferences::default();
    if !VALID_THEME_MODES.contains(&prefs.theme_mode.as_str()) {
        prefs.theme_mode = defaults.theme_mode;
    }
    if !VALID_ACCENTS.contains(&prefs.accent.as_str()) {
        prefs.accent = defaults.accent;
    }
    if !VALID_SUBTITLE_MODES.contains(&prefs.subtitle_ass_mode.as_str()) {
        prefs.subtitle_ass_mode = defaults.subtitle_ass_mode;
    }
    if !VALID_SORT_ORDERS.contains(&prefs.library_sort_order.as_str()) {
        prefs.library_sort_order = defaults.library_sort_order;
    }
    if prefs.seek_increment_sec == 0 || prefs.seek_increment_sec > 120 {
        prefs.seek_increment_sec = defaults.seek_increment_sec;
    }
    if prefs.library_sort_by.trim().is_empty() {
        prefs.library_sort_by = defaults.library_sort_by;
    }
    prefs
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    fn temp_prefs() -> (std::path::PathBuf, PreferencesStore) {
        let dir = std::env::temp_dir().join(format!("jellyx-core-prefs-{}", Uuid::new_v4()));
        let store = Arc::new(FileKeyValueStore::with_path(dir.join("store.json")).unwrap());
        (dir, PreferencesStore::new(store))
    }

    #[test]
    fn loads_defaults_when_empty() {
        let (dir, prefs) = temp_prefs();
        assert_eq!(prefs.load(), UserPreferences::default());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_merges_partial_patch_and_persists() {
        let (dir, prefs) = temp_prefs();

        let updated = prefs
            .save(serde_json::json!({
                "accent": "emerald",
                "seekIncrementSec": 15,
                "autoSkipIntro": true,
                "unknownFieldIgnored": true
            }))
            .unwrap();

        assert_eq!(updated.accent, "emerald");
        assert_eq!(updated.seek_increment_sec, 15);
        assert!(updated.auto_skip_intro);
        assert_eq!(updated.theme_mode, "dark");
        assert!(updated.home_show_live_tv);

        // Second patch preserves fields from first patch.
        let updated2 = prefs
            .save(serde_json::json!({ "librarySortOrder": "Descending" }))
            .unwrap();
        assert_eq!(updated2.accent, "emerald");
        assert_eq!(updated2.seek_increment_sec, 15);
        assert_eq!(updated2.library_sort_order, "Descending");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sanitizes_invalid_values_and_rejects_non_object_patch() {
        let (dir, prefs) = temp_prefs();

        assert!(prefs.save(serde_json::json!("bad")).is_err());

        let sanitized = prefs
            .save(serde_json::json!({
                "accent": "invalid-accent",
                "themeMode": "sepia",
                "seekIncrementSec": 0
            }))
            .unwrap();
        assert_eq!(sanitized.accent, "jellyfin");
        assert_eq!(sanitized.theme_mode, "dark");
        assert_eq!(sanitized.seek_increment_sec, 10);

        let _ = fs::remove_dir_all(dir);
    }
}
