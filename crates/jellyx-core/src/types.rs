use serde::{Deserialize, Serialize};

/// Hardware memory tier matching `@jellyx/core`'s `RamProfileTier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RamProfileTier {
    Low,
    Medium,
    High,
}

impl RamProfileTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Medium => "MEDIUM",
            Self::High => "HIGH",
        }
    }
}

/// Hardware and codec capabilities matching `@jellyx/platform`'s `PlatformCapabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformCapabilities {
    pub supports_dolby_vision: bool,
    pub supports_hdr10_plus: bool,
    pub supports_hdr10: bool,
    pub supports_4k_hevc_hw: bool,
    pub is_low_ram_device: bool,
    pub total_ram_mb: u64,
    pub supports_true_hd: bool,
    pub supports_dts: bool,
    pub supports_atmos: bool,
    pub requires_mp4_for_dolby_vision: bool,
}

impl Default for PlatformCapabilities {
    fn default() -> Self {
        Self {
            supports_dolby_vision: false,
            supports_hdr10_plus: false,
            supports_hdr10: true,
            supports_4k_hevc_hw: true,
            is_low_ram_device: false,
            total_ram_mb: 8192,
            supports_true_hd: true,
            supports_dts: true,
            supports_atmos: true,
            requires_mp4_for_dolby_vision: false,
        }
    }
}

/// User preferences matching `@jellyx/ui`'s `UserPreferences`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserPreferences {
    pub theme_mode: String,
    pub accent: String,
    pub subtitle_ass_mode: String,
    pub preferred_audio_language: String,
    pub preferred_subtitle_language: String,
    pub home_show_continue_watching: bool,
    pub home_show_next_up: bool,
    pub home_show_favorites: bool,
    pub home_show_latest: bool,
    pub home_show_live_tv: bool,
    pub seek_increment_sec: u32,
    pub auto_skip_intro: bool,
    pub auto_skip_outro: bool,
    pub library_sort_by: String,
    pub library_sort_order: String,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            theme_mode: "dark".to_string(),
            accent: "jellyfin".to_string(),
            subtitle_ass_mode: "auto".to_string(),
            preferred_audio_language: String::new(),
            preferred_subtitle_language: String::new(),
            home_show_continue_watching: true,
            home_show_next_up: true,
            home_show_favorites: true,
            home_show_latest: true,
            home_show_live_tv: true,
            seek_increment_sec: 10,
            auto_skip_intro: false,
            auto_skip_outro: false,
            library_sort_by: "SortName".to_string(),
            library_sort_order: "Ascending".to_string(),
        }
    }
}

/// Authenticated user record associated with a Jellyfin server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerUser {
    pub id: String,
    pub name: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_image_tag: Option<String>,
}

/// Persisted Jellyfin server entry compatible with `@jellyx/jellyfin`'s `ServerRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRecord {
    #[serde(alias = "serverId")]
    pub id: String,
    pub name: String,
    pub active_address: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<ServerUser>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<String>,
    #[serde(default)]
    pub is_offline_placeholder: bool,
}

/// OTA / desktop update metadata matching `@jellyx/core`'s `AppUpdateInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateInfo {
    pub version_name: String,
    pub version_code: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apk_url: Option<String>,
    pub download_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default)]
    pub release_notes: String,
    #[serde(default)]
    pub mandatory: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_profile_tier_serializes_screaming_snake_case() {
        assert_eq!(serde_json::to_string(&RamProfileTier::Low).unwrap(), "\"LOW\"");
        assert_eq!(
            serde_json::to_string(&RamProfileTier::Medium).unwrap(),
            "\"MEDIUM\""
        );
        assert_eq!(
            serde_json::to_string(&RamProfileTier::High).unwrap(),
            "\"HIGH\""
        );
        let parsed: RamProfileTier = serde_json::from_str("\"HIGH\"").unwrap();
        assert_eq!(parsed, RamProfileTier::High);
    }

    #[test]
    fn platform_capabilities_camel_case_roundtrip() {
        let caps = PlatformCapabilities {
            supports_dolby_vision: true,
            supports_hdr10_plus: false,
            supports_hdr10: true,
            supports_4k_hevc_hw: true,
            is_low_ram_device: false,
            total_ram_mb: 16384,
            supports_true_hd: true,
            supports_dts: true,
            supports_atmos: true,
            requires_mp4_for_dolby_vision: false,
        };
        let value = serde_json::to_value(&caps).unwrap();
        assert_eq!(value["supportsDolbyVision"], true);
        assert_eq!(value["supportsHdr10Plus"], false);
        assert_eq!(value["supports4kHevcHw"], true);
        assert_eq!(value["totalRamMb"], 16384);
        assert_eq!(value["requiresMp4ForDolbyVision"], false);

        let decoded: PlatformCapabilities = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, caps);
    }

    #[test]
    fn user_preferences_defaults_match_jellyx() {
        let prefs = UserPreferences::default();
        assert_eq!(prefs.theme_mode, "dark");
        assert_eq!(prefs.accent, "jellyfin");
        assert_eq!(prefs.subtitle_ass_mode, "auto");
        assert!(prefs.home_show_continue_watching);
        assert!(prefs.home_show_next_up);
        assert!(prefs.home_show_favorites);
        assert!(prefs.home_show_latest);
        assert!(prefs.home_show_live_tv);
        assert_eq!(prefs.seek_increment_sec, 10);
        assert!(!prefs.auto_skip_intro);
        assert!(!prefs.auto_skip_outro);
        assert_eq!(prefs.library_sort_by, "SortName");
        assert_eq!(prefs.library_sort_order, "Ascending");
    }

    #[test]
    fn server_record_accepts_server_id_alias() {
        let json = serde_json::json!({
            "serverId": "srv-123",
            "name": "Home",
            "activeAddress": "http://192.168.1.10:8096",
            "addresses": ["http://192.168.1.10:8096"],
            "isOfflinePlaceholder": false,
            "user": {
                "id": "u-1",
                "name": "axel",
                "accessToken": "tok-abc"
            }
        });
        let record: ServerRecord = serde_json::from_value(json).unwrap();
        assert_eq!(record.id, "srv-123");
        assert_eq!(record.user.as_ref().unwrap().name, "axel");
        assert!(record.user.as_ref().unwrap().primary_image_tag.is_none());

        let out = serde_json::to_value(&record).unwrap();
        assert_eq!(out["id"], "srv-123");
        assert_eq!(out["activeAddress"], "http://192.168.1.10:8096");
        assert_eq!(out["isOfflinePlaceholder"], false);
    }

    #[test]
    fn app_update_info_deserializes_with_optional_fields() {
        let json = serde_json::json!({
            "versionName": "0.2.0",
            "versionCode": 2,
            "downloadUrl": "https://example.com/app.AppImage",
            "releaseNotes": "Bug fixes",
            "mandatory": false
        });
        let info: AppUpdateInfo = serde_json::from_value(json).unwrap();
        assert_eq!(info.version_name, "0.2.0");
        assert_eq!(info.version_code, 2);
        assert!(info.sha256.is_none());
        assert!(info.bundle_url.is_none());
    }
}
