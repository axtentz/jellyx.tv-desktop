use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::error::OsError;

/// Determines whether `GDK_BACKEND=x11` should be forced on Linux so `libmpv --wid`
/// embeds cleanly under XWayland alongside a transparent WebKitGTK window.
pub fn should_force_x11_backend(
    wayland_display: Option<&str>,
    x11_display: Option<&str>,
    gdk_backend: Option<&str>,
    keep_wayland: bool,
) -> bool {
    if keep_wayland {
        return false;
    }
    let has_wayland = wayland_display.is_some_and(|v| !v.trim().is_empty());
    let has_x11 = x11_display.is_some_and(|v| !v.trim().is_empty());
    let gdk_allows_x11 = gdk_backend.is_none_or(|v| {
        let trimmed = v.trim();
        trimmed.is_empty() || trimmed.to_ascii_lowercase().starts_with("wayland")
    });
    has_wayland && has_x11 && gdk_allows_x11
}

/// Call early in `main()` before creating GTK/WebKit windows or spawning worker threads.
///
/// On Linux, when both `WAYLAND_DISPLAY` and `DISPLAY` are present (including Hyprland
/// which exports `GDK_BACKEND=wayland`), forces `GDK_BACKEND=x11` unless
/// `JELLYX_KEEP_WAYLAND=1|true` so `libmpv --wid` works reliably on XWayland.
/// Also disables the WebKitGTK DMA-BUF renderer if unset to prevent blank windows.
pub fn configure_linux_gdk_backend() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        if std::env::var("WEBKIT_DISABLE_DMABUF_RENDERER")
            .ok()
            .is_none_or(|v| v.trim().is_empty())
        {
            // SAFETY: Intended to be called once during single-threaded startup before GTK init.
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
            info!("Setting WEBKIT_DISABLE_DMABUF_RENDERER=1 for Linux WebKitGTK compatibility");
        }

        let wayland = std::env::var("WAYLAND_DISPLAY").ok();
        let display = std::env::var("DISPLAY").ok();
        let gdk = std::env::var("GDK_BACKEND").ok();
        let keep_wayland = std::env::var("JELLYX_KEEP_WAYLAND")
            .ok()
            .is_some_and(|v| {
                let t = v.trim();
                t == "1" || t.eq_ignore_ascii_case("true")
            });

        if should_force_x11_backend(
            wayland.as_deref(),
            display.as_deref(),
            gdk.as_deref(),
            keep_wayland,
        ) {
            // SAFETY: Intended to be called once during single-threaded startup before GTK init.
            std::env::set_var("GDK_BACKEND", "x11");
            info!("Forcing GDK_BACKEND=x11 for XWayland libmpv --wid compatibility");
            return Some("x11");
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Native X11/Win32 surface geometry used to embed `libmpv` behind the WebView OSD.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowEmbedConfig {
    pub wid: i64,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

impl WindowEmbedConfig {
    pub fn new(wid: i64, width: u32, height: u32, scale_factor: f64) -> Result<Self, OsError> {
        if wid == 0 {
            return Err(OsError::InvalidWindowEmbed(
                "window handle (wid) must be non-zero".to_string(),
            ));
        }
        if !scale_factor.is_finite() || scale_factor <= 0.0 {
            return Err(OsError::InvalidWindowEmbed(
                "scale_factor must be finite and positive".to_string(),
            ));
        }
        Ok(Self {
            wid,
            width,
            height,
            scale_factor,
        })
    }

    pub fn physical_width(&self) -> u32 {
        ((self.width as f64) * self.scale_factor).round().max(0.0) as u32
    }

    pub fn physical_height(&self) -> u32 {
        ((self.height as f64) * self.scale_factor).round().max(0.0) as u32
    }

    pub fn is_zero_sized(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// Thread-safe tracker for the currently attached X11/Win32 `libmpv` host surface.
#[derive(Default)]
pub struct EmbedSurfaceTracker {
    current: Mutex<Option<WindowEmbedConfig>>,
}

impl EmbedSurfaceTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach(&self, config: WindowEmbedConfig) {
        *self.current.lock() = Some(config);
    }

    pub fn resize(&self, width: u32, height: u32, scale_factor: Option<f64>) -> Result<Option<WindowEmbedConfig>, OsError> {
        let mut guard = self.current.lock();
        if let Some(cfg) = guard.as_mut() {
            if let Some(scale) = scale_factor {
                if !scale.is_finite() || scale <= 0.0 {
                    return Err(OsError::InvalidWindowEmbed(
                        "scale_factor must be finite and positive".to_string(),
                    ));
                }
                cfg.scale_factor = scale;
            }
            cfg.width = width;
            cfg.height = height;
            return Ok(Some(*cfg));
        }
        Ok(None)
    }

    pub fn detach(&self) -> Option<WindowEmbedConfig> {
        self.current.lock().take()
    }

    pub fn snapshot(&self) -> Option<WindowEmbedConfig> {
        *self.current.lock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdk_backend_policy_only_forces_x11_when_appropriate() {
        assert!(should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            None,
            false
        ));
        assert!(should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            Some(""),
            false
        ));
        assert!(should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            Some("wayland"),
            false
        ));
        assert!(should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            Some("wayland,x11"),
            false
        ));
        assert!(should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            Some("WAYLAND,x11"),
            false
        ));
        assert!(!should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            Some("wayland"),
            true
        ));
        assert!(!should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            Some("wayland,x11"),
            true
        ));
        assert!(!should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            Some("x11"),
            false
        ));
        assert!(!should_force_x11_backend(
            Some("wayland-0"),
            Some(":0"),
            Some("x11,wayland"),
            false
        ));
        assert!(!should_force_x11_backend(
            Some("wayland-0"),
            None,
            None,
            false
        ));
        assert!(!should_force_x11_backend(None, Some(":0"), None, false));
    }

    #[test]
    fn window_embed_config_validates_and_scales() {
        assert!(WindowEmbedConfig::new(0, 1280, 720, 1.0).is_err());
        assert!(WindowEmbedConfig::new(42, 1280, 720, 0.0).is_err());
        assert!(WindowEmbedConfig::new(42, 1280, 720, f64::NAN).is_err());

        let cfg = WindowEmbedConfig::new(12345, 1920, 1080, 1.5).unwrap();
        assert_eq!(cfg.physical_width(), 2880);
        assert_eq!(cfg.physical_height(), 1620);
        assert!(!cfg.is_zero_sized());

        let minimized = WindowEmbedConfig::new(12345, 0, 720, 1.0).unwrap();
        assert!(minimized.is_zero_sized());
    }

    #[test]
    fn embed_surface_tracker_lifecycle() {
        let tracker = EmbedSurfaceTracker::new();
        assert!(tracker.snapshot().is_none());

        let cfg = WindowEmbedConfig::new(99, 1280, 720, 1.0).unwrap();
        tracker.attach(cfg);
        assert_eq!(tracker.snapshot(), Some(cfg));

        let resized = tracker.resize(1920, 1080, Some(2.0)).unwrap().unwrap();
        assert_eq!(resized.wid, 99);
        assert_eq!(resized.physical_width(), 3840);
        assert_eq!(resized.physical_height(), 2160);

        assert!(tracker.resize(800, 600, Some(-1.0)).is_err());

        let detached = tracker.detach();
        assert_eq!(detached, Some(resized));
        assert!(tracker.snapshot().is_none());
    }
}
