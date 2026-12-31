use jellyx_core::{FileKeyValueStore, PlatformCapabilities, RamProfileTier};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::OsError;

const DEVICE_ID_KEY: &str = "jellyx:desktop:device_id";
const LOW_RAM_MAX_MB: u64 = 1536;
const MEDIUM_RAM_MAX_MB: u64 = 3499;
const FALLBACK_RAM_MB: u64 = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayServer {
    X11,
    Wayland,
    Win32,
    Unknown,
}

impl DisplayServer {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::X11 => "x11",
            Self::Wayland => "wayland",
            Self::Win32 => "win32",
            Self::Unknown => "unknown",
        }
    }
}

/// Parses `MemTotal:` in megabytes from Linux `/proc/meminfo` content.
pub fn parse_meminfo_total_mb(content: &str) -> Option<u64> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

/// Detects total system RAM in megabytes.
#[cfg(target_os = "linux")]
pub fn detect_total_ram_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|raw| parse_meminfo_total_mb(&raw))
        .filter(|&mb| mb > 0)
        .unwrap_or(FALLBACK_RAM_MB)
}

#[cfg(target_os = "windows")]
pub fn detect_total_ram_mb() -> u64 {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };

    // SAFETY: `status.length` is initialized to the struct size and pointer is valid.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 && status.total_phys > 0 {
        status.total_phys / (1024 * 1024)
    } else {
        FALLBACK_RAM_MB
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn detect_total_ram_mb() -> u64 {
    FALLBACK_RAM_MB
}

/// Resolves the JellyX memory tier (`LOW`, `MEDIUM`, `HIGH`) matching `spec/constants.json`.
pub fn resolve_ram_profile(total_ram_mb: u64, is_low_ram: bool) -> RamProfileTier {
    if is_low_ram || total_ram_mb <= LOW_RAM_MAX_MB {
        RamProfileTier::Low
    } else if total_ram_mb <= MEDIUM_RAM_MAX_MB {
        RamProfileTier::Medium
    } else {
        RamProfileTier::High
    }
}

pub(crate) fn detect_display_server_from_env(
    gdk_backend: Option<&str>,
    xdg_session_type: Option<&str>,
    wayland_display: Option<&str>,
    display: Option<&str>,
) -> DisplayServer {
    if let Some(backend) = gdk_backend.map(str::trim).filter(|s| !s.is_empty()) {
        let first = backend
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if first == "x11" {
            return DisplayServer::X11;
        }
        if first == "wayland" {
            return DisplayServer::Wayland;
        }
    }

    if let Some(session) = xdg_session_type.map(|s| s.trim().to_ascii_lowercase()) {
        if session == "x11" {
            return DisplayServer::X11;
        }
        if session == "wayland" {
            return DisplayServer::Wayland;
        }
    }

    if wayland_display.is_some_and(|s| !s.trim().is_empty()) {
        return DisplayServer::Wayland;
    }
    if display.is_some_and(|s| !s.trim().is_empty()) {
        return DisplayServer::X11;
    }
    DisplayServer::Unknown
}

/// Detects the active desktop display server (`x11`, `wayland`, `win32`, or `unknown`).
pub fn detect_display_server() -> DisplayServer {
    #[cfg(target_os = "windows")]
    {
        DisplayServer::Win32
    }
    #[cfg(target_os = "linux")]
    {
        let gdk_backend = std::env::var("GDK_BACKEND").ok();
        let xdg_session = std::env::var("XDG_SESSION_TYPE").ok();
        let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
        let display = std::env::var("DISPLAY").ok();
        detect_display_server_from_env(
            gdk_backend.as_deref(),
            xdg_session.as_deref(),
            wayland_display.as_deref(),
            display.as_deref(),
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        DisplayServer::Unknown
    }
}

/// Returns desktop Direct Play capabilities with detected system RAM.
pub fn detect_capabilities() -> PlatformCapabilities {
    let total_ram_mb = detect_total_ram_mb();
    let is_low_ram_device = total_ram_mb <= LOW_RAM_MAX_MB;

    PlatformCapabilities {
        supports_dolby_vision: false,
        supports_hdr10_plus: false,
        supports_hdr10: true,
        supports_4k_hevc_hw: true,
        is_low_ram_device,
        total_ram_mb,
        supports_true_hd: true,
        supports_dts: true,
        supports_atmos: true,
        requires_mp4_for_dolby_vision: false,
    }
}

fn detect_hostname() -> String {
    if let Ok(name) = std::env::var("HOSTNAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(name) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "Desktop".to_string()
}

/// Persistent desktop device identity sent in Jellyfin authorization headers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceIdentity {
    pub device_id: String,
    pub device_name: String,
}

impl DeviceIdentity {
    pub fn load_or_create(store: &FileKeyValueStore) -> Result<Self, OsError> {
        let hostname = detect_hostname();
        Self::with_hostname(store, &hostname)
    }

    pub fn with_hostname(store: &FileKeyValueStore, hostname: &str) -> Result<Self, OsError> {
        let device_id = match store.get_string(DEVICE_ID_KEY)? {
            Some(existing) if !existing.trim().is_empty() => existing,
            _ => {
                let generated = Uuid::new_v4().to_string();
                store.set_string(DEVICE_ID_KEY, &generated, None)?;
                generated
            }
        };

        let label = hostname.trim();
        let device_name = if label.is_empty() {
            "JellyX Desktop".to_string()
        } else {
            format!("JellyX Desktop ({label})")
        };

        Ok(Self {
            device_id,
            device_name,
        })
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_proc_meminfo_total_mb() {
        let sample = "\
MemTotal:       16384000 kB
MemFree:         4096000 kB
MemAvailable:    8192000 kB
";
        assert_eq!(parse_meminfo_total_mb(sample), Some(16000));
        assert_eq!(parse_meminfo_total_mb("MemFree: 100 kB\n"), None);
    }

    #[test]
    fn resolves_ram_profile_thresholds() {
        assert_eq!(resolve_ram_profile(1024, false), RamProfileTier::Low);
        assert_eq!(resolve_ram_profile(1536, false), RamProfileTier::Low);
        assert_eq!(resolve_ram_profile(8192, true), RamProfileTier::Low);
        assert_eq!(resolve_ram_profile(1537, false), RamProfileTier::Medium);
        assert_eq!(resolve_ram_profile(3499, false), RamProfileTier::Medium);
        assert_eq!(resolve_ram_profile(3500, false), RamProfileTier::High);
        assert_eq!(resolve_ram_profile(16384, false), RamProfileTier::High);
    }

    #[test]
    fn detects_display_server_precedence() {
        assert_eq!(
            detect_display_server_from_env(Some("x11"), Some("wayland"), Some("wayland-0"), Some(":0")),
            DisplayServer::X11
        );
        assert_eq!(
            detect_display_server_from_env(None, Some("wayland"), Some("wayland-0"), None),
            DisplayServer::Wayland
        );
        assert_eq!(
            detect_display_server_from_env(None, None, Some("wayland-0"), Some(":0")),
            DisplayServer::Wayland
        );
        assert_eq!(
            detect_display_server_from_env(None, None, None, Some(":0")),
            DisplayServer::X11
        );
        assert_eq!(
            detect_display_server_from_env(None, None, None, None),
            DisplayServer::Unknown
        );
    }

    #[test]
    fn detect_capabilities_sets_desktop_direct_play_flags() {
        let caps = detect_capabilities();
        assert!(caps.total_ram_mb > 0);
        assert!(caps.supports_4k_hevc_hw);
        assert!(caps.supports_hdr10);
        assert!(caps.supports_dts);
        assert!(caps.supports_true_hd);
        assert!(caps.supports_atmos);
        assert!(!caps.requires_mp4_for_dolby_vision);
    }

    #[test]
    fn device_identity_persists_uuid_and_formats_name() {
        let dir = std::env::temp_dir().join(format!("jellyx-os-id-{}", Uuid::new_v4()));
        let store = FileKeyValueStore::with_path(dir.join("store.json")).unwrap();

        let first = DeviceIdentity::with_hostname(&store, "workstation").unwrap();
        let second = DeviceIdentity::with_hostname(&store, "workstation").unwrap();

        assert_eq!(first.device_id(), second.device_id());
        assert!(Uuid::parse_str(first.device_id()).is_ok());
        assert_eq!(first.device_name(), "JellyX Desktop (workstation)");

        let blank = DeviceIdentity::with_hostname(&store, "  ").unwrap();
        assert_eq!(blank.device_name(), "JellyX Desktop");

        let _ = fs::remove_dir_all(dir);
    }
}
