use std::sync::atomic::Ordering;

use jellyx_core::{PlatformCapabilities, RamProfileTier, UserPreferences};
use jellyx_jellyfin::ServerRecord;
use jellyx_os::resolve_ram_profile;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, State};

use crate::state::AppState;
use crate::telemetry::{
    ManualReportResult, TelemetryErrorContext, TelemetryPlaybackContext, TelemetryStatus,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppBootstrapPayload {
    pub initial_route: Value,
    pub initial_preferences: UserPreferences,
    pub capabilities: PlatformCapabilities,
    pub device_id: String,
    pub device_name: String,
    pub ram_tier: RamProfileTier,
    pub current_server: Option<ServerRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    pub mpv_available: bool,
}

#[tauri::command]
pub async fn app_bootstrap(state: State<'_, AppState>) -> Result<AppBootstrapPayload, String> {
    let current_server = state.setup.get_current_server();
    let has_valid_session = current_server
        .as_ref()
        .and_then(|s| s.user.as_ref())
        .is_some_and(|u| !u.access_token.is_empty());

    let initial_route = if has_valid_session {
        if let Some(server) = &current_server {
            if let Some(user) = &server.user {
                state
                    .session
                    .set_credentials(&server.active_address, Some(user.access_token.clone()));
                state.session.start();
            }
        }
        state.telemetry.notify_user_authenticated();
        json!({ "name": "home" })
    } else {
        json!({ "name": "setup" })
    };

    let ram_tier = resolve_ram_profile(
        state.capabilities.total_ram_mb,
        state.capabilities.is_low_ram_device,
    );

    let base_url = current_server
        .as_ref()
        .map(|s| s.active_address.clone())
        .filter(|s| !s.is_empty());
    let access_token = current_server
        .as_ref()
        .and_then(|s| s.user.as_ref())
        .map(|u| u.access_token.clone())
        .filter(|s| !s.is_empty());
    let user_id = current_server
        .as_ref()
        .and_then(|s| s.user.as_ref())
        .map(|u| u.id.clone())
        .filter(|s| !s.is_empty());

    Ok(AppBootstrapPayload {
        initial_route,
        initial_preferences: state.prefs.load(),
        capabilities: state.capabilities.clone(),
        device_id: state.identity.device_id().to_string(),
        device_name: state.identity.device_name().to_string(),
        ram_tier,
        current_server,
        base_url,
        access_token,
        user_id,
        mpv_available: state.mpv_available,
    })
}

#[tauri::command]
pub fn os_get_capabilities(state: State<'_, AppState>) -> PlatformCapabilities {
    state.capabilities.clone()
}

#[tauri::command]
pub fn os_get_device_id(state: State<'_, AppState>) -> String {
    state.identity.device_id().to_string()
}

#[tauri::command]
pub fn os_get_device_name(state: State<'_, AppState>) -> String {
    state.identity.device_name().to_string()
}

#[tauri::command]
pub fn os_toggle_fullscreen(app: AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    let current = window.is_fullscreen().map_err(|e| e.to_string())?;
    window.set_fullscreen(!current).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn os_set_fullscreen(app: AppHandle, fullscreen: bool) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    window.set_fullscreen(fullscreen).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn os_set_player_layout(
    state: State<'_, AppState>,
    mode: String,
    controls_height: Option<i32>,
) {
    use crate::video_surface::VideoLayoutMode;
    let layout = if mode.eq_ignore_ascii_case("docked") {
        VideoLayoutMode::Docked {
            controls_height: controls_height.unwrap_or(122),
        }
    } else if mode.eq_ignore_ascii_case("collapsed") {
        VideoLayoutMode::Collapsed
    } else {
        VideoLayoutMode::Hidden
    };
    state.video_surface.set_layout(layout);
}

#[cfg(target_os = "linux")]
fn hyprland_query_window_state() -> Option<(bool, bool, i32, i32)> {
    use std::process::Command;

    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return None;
    }
    let pid = std::process::id() as u64;
    let clients_out = Command::new("hyprctl").args(["clients", "-j"]).output().ok()?;
    let clients: Value = serde_json::from_slice(&clients_out.stdout).ok()?;
    let win = clients
        .as_array()?
        .iter()
        .find(|c| c.get("pid").and_then(Value::as_u64) == Some(pid))?;
    let is_floating = win.get("floating").and_then(Value::as_bool).unwrap_or(false);
    let is_pinned = win.get("pinned").and_then(Value::as_bool).unwrap_or(false);

    let (mut mon_w, mut mon_h) = (1920i32, 1080i32);
    if let Ok(mons_out) = Command::new("hyprctl").args(["monitors", "-j"]).output() {
        if let Ok(mons) = serde_json::from_slice::<Value>(&mons_out.stdout) {
            if let Some(arr) = mons.as_array() {
                if let Some(mon) = arr
                    .iter()
                    .find(|m| m.get("focused").and_then(Value::as_bool) == Some(true))
                    .or_else(|| arr.first())
                {
                    mon_w = mon.get("width").and_then(Value::as_i64).unwrap_or(1920) as i32;
                    mon_h = mon.get("height").and_then(Value::as_i64).unwrap_or(1080) as i32;
                }
            }
        }
    }
    Some((is_floating, is_pinned, mon_w, mon_h))
}

#[cfg(target_os = "linux")]
fn hyprland_enter_floating_mini(state: &AppState, mini_w: f64, mini_h: f64) {
    use std::process::Command;

    let Some((is_floating, is_pinned, mon_w, mon_h)) = hyprland_query_window_state() else {
        return;
    };
    {
        let mut fs = state.floating_state.lock();
        fs.hyprland_was_tiled = !is_floating;
        fs.hyprland_was_pinned = is_pinned;
    }
    let pid = std::process::id();
    let w = mini_w.round() as i32;
    let h = mini_h.round() as i32;
    let x = (mon_w - w - 24).max(16);
    let y = (mon_h - h - 24).max(40);
    let mut cmds = Vec::new();
    if !is_floating {
        cmds.push(format!("dispatch setfloating pid:{pid}"));
    }
    cmds.push(format!("dispatch resizewindowpixel exact {w} {h},pid:{pid}"));
    cmds.push(format!("dispatch movewindowpixel exact {x} {y},pid:{pid}"));
    if !is_pinned {
        cmds.push(format!("dispatch pin pid:{pid}"));
    }
    let _ = Command::new("hyprctl")
        .args(["--batch", &cmds.join(" ; ")])
        .status();
}

#[cfg(target_os = "linux")]
fn hyprland_exit_floating_mini(state: &AppState) {
    use std::process::Command;

    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return;
    }
    let (was_tiled, was_pinned) = {
        let mut fs = state.floating_state.lock();
        let t = fs.hyprland_was_tiled;
        let p = fs.hyprland_was_pinned;
        fs.hyprland_was_tiled = false;
        fs.hyprland_was_pinned = false;
        (t, p)
    };
    let pid = std::process::id();
    let mut cmds = Vec::new();
    if !was_pinned {
        cmds.push(format!("dispatch pin pid:{pid}"));
    }
    if was_tiled {
        cmds.push(format!("dispatch settiled pid:{pid}"));
    }
    if !cmds.is_empty() {
        let _ = Command::new("hyprctl")
            .args(["--batch", &cmds.join(" ; ")])
            .status();
    }
}

pub fn apply_floating_mini_player(
    app: &AppHandle,
    state: &AppState,
    enabled: bool,
) -> Result<bool, String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;

    if enabled {
        if state.floating_active.load(Ordering::SeqCst) {
            return Ok(true);
        }
        let was_fullscreen = window.is_fullscreen().unwrap_or(false);
        let was_maximized = window.is_maximized().unwrap_or(false);
        let saved_size = window.outer_size().ok().map(|s| (s.width, s.height));
        let saved_position = window.outer_position().ok().map(|p| (p.x, p.y));
        let (mini_w, mini_h) = {
            let mut fs = state.floating_state.lock();
            fs.was_fullscreen = was_fullscreen;
            fs.was_maximized = was_maximized;
            fs.saved_size = saved_size;
            fs.saved_position = saved_position;
            fs.last_mini_size
        };

        if was_fullscreen {
            let _ = window.set_fullscreen(false);
        }
        if was_maximized {
            let _ = window.unmaximize();
        }
        let _ = window.set_min_size(Some(LogicalSize::new(320.0_f64, 180.0_f64)));
        let _ = window.set_decorations(false);
        let _ = window.set_always_on_top(true);
        let _ = window.set_size(LogicalSize::new(mini_w, mini_h));

        #[cfg(target_os = "linux")]
        hyprland_enter_floating_mini(state, mini_w, mini_h);

        state.floating_active.store(true, Ordering::SeqCst);
        let _ = app.emit("window:floating-changed", true);
        Ok(true)
    } else {
        if !state.floating_active.load(Ordering::SeqCst) {
            return Ok(false);
        }

        #[cfg(target_os = "linux")]
        hyprland_exit_floating_mini(state);

        let scale = window.scale_factor().unwrap_or(1.0);
        let (saved_size, saved_position, was_maximized, was_fullscreen) = {
            let mut fs = state.floating_state.lock();
            if let Ok(inner) = window.inner_size() {
                let lw = inner.width as f64 / scale;
                let lh = inner.height as f64 / scale;
                if (300.0..=820.0).contains(&lw) && (168.0..=820.0).contains(&lh) {
                    fs.last_mini_size = (lw.round(), lh.round());
                }
            }
            (
                fs.saved_size,
                fs.saved_position,
                fs.was_maximized,
                fs.was_fullscreen,
            )
        };

        let _ = window.set_always_on_top(false);
        let _ = window.set_decorations(true);
        let _ = window.set_min_size(Some(LogicalSize::new(360.0_f64, 202.0_f64)));
        if let Some((w, h)) = saved_size {
            let _ = window.set_size(PhysicalSize::new(w, h));
        }
        if let Some((x, y)) = saved_position {
            let _ = window.set_position(PhysicalPosition::new(x, y));
        }
        if was_maximized {
            let _ = window.maximize();
        }
        if was_fullscreen {
            let _ = window.set_fullscreen(true);
        }

        state.floating_active.store(false, Ordering::SeqCst);
        let _ = app.emit("window:floating-changed", false);
        Ok(false)
    }
}

#[tauri::command]
pub fn os_set_floating_mini_player(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<bool, String> {
    apply_floating_mini_player(&app, &state, enabled)
}

#[tauri::command]
pub fn os_is_floating_mini_player(state: State<'_, AppState>) -> bool {
    state.floating_active.load(Ordering::SeqCst)
}

#[tauri::command]
pub fn os_start_dragging(app: AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    window.start_dragging().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn telemetry_get_status(state: State<'_, AppState>) -> TelemetryStatus {
    state.telemetry.status()
}

#[tauri::command]
pub async fn telemetry_send_manual_report(
    state: State<'_, AppState>,
    note: Option<String>,
) -> Result<ManualReportResult, String> {
    Ok(state.telemetry.send_manual_report(note).await)
}

#[tauri::command]
pub fn telemetry_report_error(
    state: State<'_, AppState>,
    code: String,
    message: String,
    domain: Option<String>,
    http_status: Option<u16>,
    is_fatal: Option<bool>,
    stacktrace: Option<String>,
    playback: Option<TelemetryPlaybackContext>,
) {
    state.telemetry.report_playback_error(
        playback,
        TelemetryErrorContext {
            code,
            message,
            domain: domain.unwrap_or_else(|| "frontend".to_string()),
            http_status,
            is_fatal: is_fatal.unwrap_or(false),
        },
        stacktrace,
    );
}

#[tauri::command]
pub async fn os_exit_app(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.shutdown().await;
    app.exit(0);
    Ok(())
}
