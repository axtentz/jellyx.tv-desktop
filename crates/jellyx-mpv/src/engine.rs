use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use parking_lot::Mutex;
use serde::Deserialize;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::ffi::{
    is_libmpv_available, MpvError, MpvEvent, MpvEventEndFile, MpvEventLogMessage,
    MpvEventProperty, MpvHandle, MpvLibrary, MPV_EVENT_END_FILE, MPV_EVENT_FILE_LOADED,
    MPV_EVENT_LOG_MESSAGE, MPV_EVENT_NONE, MPV_EVENT_PLAYBACK_RESTART, MPV_EVENT_PROPERTY_CHANGE,
    MPV_EVENT_SEEK, MPV_EVENT_SHUTDOWN, MPV_EVENT_START_FILE, MPV_FORMAT_DOUBLE, MPV_FORMAT_FLAG,
    MPV_FORMAT_INT64, MPV_FORMAT_NONE, MPV_FORMAT_STRING,
};
use crate::types::{PlaybackTrack, PlaybackTrackType, VideoZoomMode};

/// Value payload decoded from `mpv_event_property`.
#[derive(Debug, Clone, PartialEq)]
pub enum MpvPropertyValue {
    None,
    String(String),
    Flag(bool),
    Int64(i64),
    Double(f64),
}

/// High-level events emitted by an `MpvBackend` event loop.
#[derive(Debug, Clone, PartialEq)]
pub enum MpvBackendEvent {
    StartFile,
    FileLoaded,
    EndFile { reason: c_int, error: c_int },
    Seek,
    PlaybackRestart,
    Shutdown,
    PropertyChanged {
        name: String,
        value: MpvPropertyValue,
    },
    LogMessage {
        level: String,
        prefix: String,
        text: String,
    },
}

/// Properties configured on `mpv` for a given `VideoZoomMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZoomProperties {
    pub panscan: &'static str,
    pub keepaspect: &'static str,
    pub video_zoom: &'static str,
}

/// Map `VideoZoomMode` to exact `mpv` scaling properties.
pub fn zoom_mode_properties(mode: VideoZoomMode) -> ZoomProperties {
    match mode {
        VideoZoomMode::Contain => ZoomProperties {
            panscan: "0.0",
            keepaspect: "yes",
            video_zoom: "0.0",
        },
        VideoZoomMode::Fill => ZoomProperties {
            panscan: "1.0",
            keepaspect: "yes",
            video_zoom: "0.0",
        },
        VideoZoomMode::Zoom219 => ZoomProperties {
            panscan: "0.0",
            keepaspect: "yes",
            video_zoom: "0.41",
        },
    }
}

/// Observed libmpv properties and their `MPV_FORMAT_*` codes.
pub const OBSERVED_PROPERTIES: &[(&str, c_int)] = &[
    ("time-pos", MPV_FORMAT_DOUBLE),
    ("duration", MPV_FORMAT_DOUBLE),
    ("pause", MPV_FORMAT_FLAG),
    ("paused-for-cache", MPV_FORMAT_FLAG),
    ("demuxer-cache-duration", MPV_FORMAT_DOUBLE),
    ("track-list", MPV_FORMAT_STRING),
    ("volume", MPV_FORMAT_DOUBLE),
    ("mute", MPV_FORMAT_FLAG),
    ("speed", MPV_FORMAT_DOUBLE),
    ("video-params", MPV_FORMAT_STRING),
    ("video-codec", MPV_FORMAT_STRING),
    ("audio-codec-name", MPV_FORMAT_STRING),
    ("file-format", MPV_FORMAT_STRING),
    ("container-fps", MPV_FORMAT_DOUBLE),
    ("estimated-vf-fps", MPV_FORMAT_DOUBLE),
    ("video-bitrate", MPV_FORMAT_DOUBLE),
    ("audio-bitrate", MPV_FORMAT_DOUBLE),
    ("frame-drop-count", MPV_FORMAT_INT64),
    ("eof-reached", MPV_FORMAT_FLAG),
];

/// Abstract playback backend so `MpvPlayerController` can run against real `libmpv`
/// or a deterministic `MockMpvBackend` in tests.
pub trait MpvBackend: Send + Sync {
    fn initialize(&self, event_tx: mpsc::UnboundedSender<MpvBackendEvent>) -> Result<(), MpvError>;
    fn attach_wid(&self, wid: i64) -> Result<(), MpvError>;
    fn set_http_headers(&self, headers: &[String]) -> Result<(), MpvError>;
    fn add_external_subtitle(
        &self,
        url: &str,
        title: Option<&str>,
        language: Option<&str>,
    ) -> Result<(), MpvError>;
    fn load_url(&self, url: &str, start_pos_sec: Option<f64>) -> Result<(), MpvError>;
    fn set_pause(&self, paused: bool) -> Result<(), MpvError>;
    fn seek_to_sec(&self, position_sec: f64) -> Result<(), MpvError>;
    fn set_audio_track(&self, track_id: i64) -> Result<(), MpvError>;
    fn set_subtitle_track(&self, track_id: Option<i64>) -> Result<(), MpvError>;
    /// Set volume on `mpv`'s native `0.0..=100.0` percentage scale.
    fn set_volume(&self, volume_pct: f64) -> Result<(), MpvError>;
    fn set_muted(&self, muted: bool) -> Result<(), MpvError>;
    fn set_speed(&self, speed: f64) -> Result<(), MpvError>;
    fn set_zoom(&self, mode: VideoZoomMode) -> Result<(), MpvError>;
    fn stop(&self) -> Result<(), MpvError>;
    fn terminate(&self);
    fn get_tracks(&self) -> Vec<PlaybackTrack>;
    fn is_available(&self) -> bool;
}

/// Raw `mpv_handle` pointer wrapper.
///
/// The libmpv client API is thread-safe for commands/properties/wakeup; only
/// `mpv_wait_event` and `mpv_terminate_destroy` require exclusive coordination,
/// which `RealMpvBackend` enforces explicitly via join-before-destroy.
#[derive(Copy, Clone)]
struct SendMpvHandle(*mut MpvHandle);

unsafe impl Send for SendMpvHandle {}
unsafe impl Sync for SendMpvHandle {}

struct RealMpvState {
    lib: MpvLibrary,
    handle: SendMpvHandle,
    stop_flag: Arc<AtomicBool>,
    event_thread: Option<JoinHandle<()>>,
}

/// Production backend backed by dynamically loaded `libmpv`.
pub struct RealMpvBackend {
    state: Mutex<Option<RealMpvState>>,
    pending_wid: Mutex<Option<i64>>,
    tracks: Mutex<Vec<PlaybackTrack>>,
    headless: bool,
}

impl Default for RealMpvBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl RealMpvBackend {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(None),
            pending_wid: Mutex::new(None),
            tracks: Mutex::new(Vec::new()),
            headless: false,
        }
    }

    /// Create a headless `libmpv` backend using `vo=null`, `ao=null`, and `hwdec=no`
    /// so streams decode cleanly in E2E tests without opening any window or audio device.
    pub fn new_headless() -> Self {
        Self {
            state: Mutex::new(None),
            pending_wid: Mutex::new(None),
            tracks: Mutex::new(Vec::new()),
            headless: true,
        }
    }

    fn with_handle<T>(
        &self,
        f: impl FnOnce(&MpvLibrary, *mut MpvHandle) -> Result<T, MpvError>,
    ) -> Result<T, MpvError> {
        let guard = self.state.lock();
        let st = guard.as_ref().ok_or(MpvError::NotInitialized)?;
        f(&st.lib, st.handle.0)
    }
}

impl Drop for RealMpvBackend {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Returns the `libmpv` initialization options for the current platform and mode.
pub fn desktop_init_options(headless: bool) -> &'static [(&'static str, &'static str)] {
    if headless {
        &[
            ("vo", "null"),
            ("ao", "null"),
            ("hwdec", "no"),
            ("cache", "yes"),
            ("demuxer-max-bytes", "128MiB"),
            ("sub-auto", "no"),
            ("keep-open", "no"),
            ("terminal", "no"),
            ("msg-level", "all=warn"),
        ]
    } else {
        #[cfg(target_os = "linux")]
        {
            &[
                ("vo", "gpu"),
                ("gpu-context", "x11egl"),
                ("hwdec", "vaapi,auto-safe"),
                ("cache", "yes"),
                ("demuxer-max-bytes", "128MiB"),
                ("sub-auto", "no"),
                ("keep-open", "no"),
            ]
        }
        #[cfg(not(target_os = "linux"))]
        {
            &[
                ("vo", "gpu"),
                ("hwdec", "auto-safe"),
                ("cache", "yes"),
                ("demuxer-max-bytes", "128MiB"),
                ("sub-auto", "no"),
                ("keep-open", "no"),
            ]
        }
    }
}

impl MpvBackend for RealMpvBackend {
    fn initialize(&self, event_tx: mpsc::UnboundedSender<MpvBackendEvent>) -> Result<(), MpvError> {
        let mut guard = self.state.lock();
        if guard.is_some() {
            return Ok(());
        }

        let lib = MpvLibrary::load()?;
        let raw_handle = lib.create()?;

        // Configure options before `mpv_initialize`.
        let init_options = desktop_init_options(self.headless);

        for (opt, val) in init_options {
            if let Err(err) = unsafe { lib.set_option_string(raw_handle, opt, val) } {
                warn!("libmpv option {opt}={val} failed: {err}");
            }
        }

        if !self.headless {
            if let Some(wid) = *self.pending_wid.lock() {
                let wid_str = wid.to_string();
                if let Err(err) = unsafe { lib.set_option_string(raw_handle, "wid", &wid_str) } {
                    warn!("libmpv option wid={wid_str} failed: {err}");
                }
            }
        }

        if let Err(err) = unsafe { lib.initialize(raw_handle) } {
            unsafe { lib.terminate_destroy(raw_handle) };
            return Err(err);
        }

        let _ = unsafe { lib.request_log_messages(raw_handle, "warn") };

        for (idx, (prop, fmt)) in OBSERVED_PROPERTIES.iter().enumerate() {
            if let Err(err) =
                unsafe { lib.observe_property(raw_handle, (idx + 1) as u64, prop, *fmt) }
            {
                warn!("libmpv observe_property({prop}) failed: {err}");
            }
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop_flag);
        let thread_lib = lib.clone();
        let thread_handle = SendMpvHandle(raw_handle);

        let event_thread = thread::Builder::new()
            .name("jellyx-mpv-events".to_string())
            .spawn(move || {
                run_event_loop(thread_lib, thread_handle, thread_stop, event_tx);
            })
            .map_err(|e| MpvError::ApiError {
                code: -20,
                message: format!("failed to spawn mpv event thread: {e}"),
            })?;

        debug!(
            "initialized libmpv from {} (api={:?})",
            lib.loaded_from(),
            lib.client_api_version()
        );

        *guard = Some(RealMpvState {
            lib,
            handle: SendMpvHandle(raw_handle),
            stop_flag,
            event_thread: Some(event_thread),
        });

        Ok(())
    }

    fn attach_wid(&self, wid: i64) -> Result<(), MpvError> {
        *self.pending_wid.lock() = Some(wid);
        if self.headless {
            return Ok(());
        }
        let guard = self.state.lock();
        if let Some(st) = guard.as_ref() {
            unsafe {
                st.lib
                    .set_property_string(st.handle.0, "wid", &wid.to_string())?;
            }
        }
        Ok(())
    }

    fn set_http_headers(&self, headers: &[String]) -> Result<(), MpvError> {
        self.with_handle(|lib, ctx| unsafe {
            lib.set_property_string(ctx, "http-header-fields", "")?;
            for header in headers {
                let trimmed = header.trim();
                if !trimmed.is_empty() {
                    lib.command(ctx, &["change-list", "http-header-fields", "append", trimmed])?;
                }
            }
            Ok(())
        })
    }

    fn add_external_subtitle(
        &self,
        url: &str,
        title: Option<&str>,
        language: Option<&str>,
    ) -> Result<(), MpvError> {
        self.with_handle(|lib, ctx| unsafe {
            let mut args: Vec<&str> = vec!["sub-add", url, "auto"];
            let has_extra = language.is_some_and(|s| !s.trim().is_empty())
                || title.is_some_and(|s| !s.trim().is_empty());
            if let Some(l) = language.filter(|s| !s.trim().is_empty()) {
                args.push(title.unwrap_or(""));
                args.push(l);
            } else if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                args.push(t);
            }
            match lib.command(ctx, &args) {
                Ok(()) => Ok(()),
                Err(_) if has_extra => lib.command(ctx, &["sub-add", url, "auto"]),
                Err(err) => Err(err),
            }
        })
    }

    fn load_url(&self, url: &str, start_pos_sec: Option<f64>) -> Result<(), MpvError> {
        self.with_handle(|lib, ctx| unsafe {
            let start_val = match start_pos_sec {
                Some(sec) if sec > 0.0 => format!("{sec:.3}"),
                _ => "none".to_string(),
            };
            let _ = lib.set_property_string(ctx, "start", &start_val);
            lib.command(ctx, &["loadfile", url, "replace"])
        })
    }

    fn set_pause(&self, paused: bool) -> Result<(), MpvError> {
        self.with_handle(|lib, ctx| unsafe {
            lib.set_property_string(ctx, "pause", if paused { "yes" } else { "no" })
        })
    }

    fn seek_to_sec(&self, position_sec: f64) -> Result<(), MpvError> {
        let target = format!("{:.3}", position_sec.max(0.0));
        self.with_handle(|lib, ctx| unsafe { lib.command(ctx, &["seek", &target, "absolute"]) })
    }

    fn set_audio_track(&self, track_id: i64) -> Result<(), MpvError> {
        let val = track_id.to_string();
        self.with_handle(|lib, ctx| unsafe { lib.set_property_string(ctx, "aid", &val) })
    }

    fn set_subtitle_track(&self, track_id: Option<i64>) -> Result<(), MpvError> {
        let val = match track_id {
            Some(id) => id.to_string(),
            None => "no".to_string(),
        };
        self.with_handle(|lib, ctx| unsafe { lib.set_property_string(ctx, "sid", &val) })
    }

    fn set_volume(&self, volume_pct: f64) -> Result<(), MpvError> {
        let clamped = volume_pct.clamp(0.0, 100.0);
        let val = format!("{clamped:.2}");
        self.with_handle(|lib, ctx| unsafe { lib.set_property_string(ctx, "volume", &val) })
    }

    fn set_muted(&self, muted: bool) -> Result<(), MpvError> {
        self.with_handle(|lib, ctx| unsafe {
            lib.set_property_string(ctx, "mute", if muted { "yes" } else { "no" })
        })
    }

    fn set_speed(&self, speed: f64) -> Result<(), MpvError> {
        let clamped = speed.clamp(0.25, 4.0);
        let val = format!("{clamped:.3}");
        self.with_handle(|lib, ctx| unsafe { lib.set_property_string(ctx, "speed", &val) })
    }

    fn set_zoom(&self, mode: VideoZoomMode) -> Result<(), MpvError> {
        let props = zoom_mode_properties(mode);
        self.with_handle(|lib, ctx| unsafe {
            lib.set_property_string(ctx, "panscan", props.panscan)?;
            lib.set_property_string(ctx, "keepaspect", props.keepaspect)?;
            lib.set_property_string(ctx, "video-zoom", props.video_zoom)
        })
    }

    fn stop(&self) -> Result<(), MpvError> {
        self.tracks.lock().clear();
        self.with_handle(|lib, ctx| unsafe { lib.command(ctx, &["stop"]) })
    }

    fn terminate(&self) {
        let taken = self.state.lock().take();
        if let Some(mut st) = taken {
            st.stop_flag.store(true, Ordering::SeqCst);
            unsafe {
                st.lib.wakeup(st.handle.0);
            }
            if let Some(handle) = st.event_thread.take() {
                let _ = handle.join();
            }
            // Event thread has exited; safe to destroy handle now.
            unsafe {
                st.lib.terminate_destroy(st.handle.0);
            }
        }
    }

    fn get_tracks(&self) -> Vec<PlaybackTrack> {
        let guard = self.state.lock();
        if let Some(st) = guard.as_ref() {
            if let Some(json) = unsafe { st.lib.get_property_string(st.handle.0, "track-list") } {
                let parsed = parse_mpv_track_list(&json);
                *self.tracks.lock() = parsed.clone();
                return parsed;
            }
        }
        self.tracks.lock().clone()
    }

    fn is_available(&self) -> bool {
        is_libmpv_available()
    }
}

fn run_event_loop(
    lib: MpvLibrary,
    handle: SendMpvHandle,
    stop_flag: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<MpvBackendEvent>,
) {
    let ctx = handle.0;
    while !stop_flag.load(Ordering::SeqCst) {
        let ev_ptr = unsafe { lib.wait_event(ctx, 0.25) };
        if ev_ptr.is_null() {
            continue;
        }
        let ev = unsafe { &*ev_ptr };
        if let Some(mapped) = decode_mpv_event(ev) {
            let is_shutdown = matches!(mapped, MpvBackendEvent::Shutdown);
            if event_tx.send(mapped).is_err() || is_shutdown {
                break;
            }
        }
    }
}

unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

fn decode_mpv_event(ev: &MpvEvent) -> Option<MpvBackendEvent> {
    match ev.event_id {
        MPV_EVENT_NONE => None,
        MPV_EVENT_SHUTDOWN => Some(MpvBackendEvent::Shutdown),
        MPV_EVENT_START_FILE => Some(MpvBackendEvent::StartFile),
        MPV_EVENT_FILE_LOADED => Some(MpvBackendEvent::FileLoaded),
        MPV_EVENT_SEEK => Some(MpvBackendEvent::Seek),
        MPV_EVENT_PLAYBACK_RESTART => Some(MpvBackendEvent::PlaybackRestart),
        MPV_EVENT_END_FILE => {
            if ev.data.is_null() {
                Some(MpvBackendEvent::EndFile {
                    reason: 0,
                    error: 0,
                })
            } else {
                let end = unsafe { &*(ev.data as *const MpvEventEndFile) };
                Some(MpvBackendEvent::EndFile {
                    reason: end.reason,
                    error: end.error,
                })
            }
        }
        MPV_EVENT_LOG_MESSAGE => {
            if ev.data.is_null() {
                return None;
            }
            let msg = unsafe { &*(ev.data as *const MpvEventLogMessage) };
            Some(MpvBackendEvent::LogMessage {
                level: unsafe { cstr_to_string(msg.level) },
                prefix: unsafe { cstr_to_string(msg.prefix) },
                text: unsafe { cstr_to_string(msg.text) },
            })
        }
        MPV_EVENT_PROPERTY_CHANGE => {
            if ev.data.is_null() {
                return None;
            }
            let prop = unsafe { &*(ev.data as *const MpvEventProperty) };
            let name = unsafe { cstr_to_string(prop.name) };
            let value = if prop.data.is_null() {
                MpvPropertyValue::None
            } else {
                match prop.format {
                    MPV_FORMAT_NONE => MpvPropertyValue::None,
                    MPV_FORMAT_FLAG => {
                        let flag = unsafe { *(prop.data as *const c_int) };
                        MpvPropertyValue::Flag(flag != 0)
                    }
                    MPV_FORMAT_INT64 => {
                        let val = unsafe { *(prop.data as *const i64) };
                        MpvPropertyValue::Int64(val)
                    }
                    MPV_FORMAT_DOUBLE => {
                        let val = unsafe { *(prop.data as *const f64) };
                        MpvPropertyValue::Double(val)
                    }
                    MPV_FORMAT_STRING => {
                        let str_ptr = unsafe { *(prop.data as *const *const c_char) };
                        if str_ptr.is_null() {
                            MpvPropertyValue::None
                        } else {
                            MpvPropertyValue::String(unsafe { cstr_to_string(str_ptr) })
                        }
                    }
                    _ => MpvPropertyValue::None,
                }
            };
            Some(MpvBackendEvent::PropertyChanged { name, value })
        }
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct RawMpvTrack {
    id: i64,
    #[serde(rename = "type")]
    track_type: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    codec: Option<String>,
    #[serde(default)]
    default: Option<bool>,
    #[serde(default)]
    selected: Option<bool>,
    #[serde(default)]
    forced: Option<bool>,
    #[serde(default)]
    external: Option<bool>,
    #[serde(default, rename = "demux-channel-count")]
    demux_channel_count: Option<u32>,
    #[serde(default, rename = "demux-w")]
    demux_w: Option<u32>,
    #[serde(default, rename = "demux-h")]
    demux_h: Option<u32>,
}

/// Parse libmpv's `track-list` JSON string into `Vec<PlaybackTrack>`.
pub fn parse_mpv_track_list(json: &str) -> Vec<PlaybackTrack> {
    let raw: Vec<RawMpvTrack> = match serde_json::from_str(json) {
        Ok(list) => list,
        Err(_) => return Vec::new(),
    };

    raw.into_iter()
        .filter_map(|t| {
            let track_type = match t.track_type.as_str() {
                "video" => PlaybackTrackType::Video,
                "audio" => PlaybackTrackType::Audio,
                "sub" => PlaybackTrackType::Subtitle,
                _ => return None,
            };

            let label = t
                .title
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| t.lang.clone().filter(|s| !s.trim().is_empty()))
                .unwrap_or_else(|| format!("{} #{}", t.track_type, t.id));

            Some(PlaybackTrack {
                id: format!("{}-{}", t.track_type, t.id),
                index: t.id,
                track_type,
                label,
                language: t.lang,
                codec: t.codec,
                is_default: t.default,
                is_forced: t.forced,
                is_external: t.external,
                channels: t.demux_channel_count,
                bitrate: None,
                width: t.demux_w,
                height: t.demux_h,
                video_range_type: None,
                delivery_url: None,
            })
        })
        .collect()
}

/// Extract `(codec_video, codec_audio, audio_channels, resolution)` from the currently
/// selected (or first available) video and audio tracks in `track-list` JSON.
pub fn parse_mpv_track_telemetry(
    json: &str,
) -> (Option<String>, Option<String>, Option<u32>, Option<String>) {
    let raw: Vec<RawMpvTrack> = match serde_json::from_str(json) {
        Ok(list) => list,
        Err(_) => return (None, None, None, None),
    };

    let pick = |kind: &str| {
        raw.iter()
            .find(|t| t.track_type == kind && t.selected == Some(true))
            .or_else(|| raw.iter().find(|t| t.track_type == kind))
    };

    let video = pick("video");
    let audio = pick("audio");

    let codec_video = video.and_then(|v| v.codec.clone()).filter(|s| !s.is_empty());
    let codec_audio = audio.and_then(|a| a.codec.clone()).filter(|s| !s.is_empty());
    let audio_channels = audio.and_then(|a| a.demux_channel_count);
    let resolution = video.and_then(|v| match (v.demux_w, v.demux_h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some(format!("{w}x{h}")),
        _ => None,
    });

    (codec_video, codec_audio, audio_channels, resolution)
}

/// Extract `(selected_audio_id, selected_sub_id)` from `track-list` JSON.
pub fn parse_mpv_selected_tracks(json: &str) -> (Option<i64>, Option<i64>) {
    let raw: Vec<RawMpvTrack> = match serde_json::from_str(json) {
        Ok(list) => list,
        Err(_) => return (None, None),
    };
    let audio = raw
        .iter()
        .find(|t| t.track_type == "audio" && t.selected == Some(true))
        .map(|t| t.id);
    let sub = raw
        .iter()
        .find(|t| t.track_type == "sub" && t.selected == Some(true))
        .map(|t| t.id);
    (audio, sub)
}

#[derive(Debug, Deserialize)]
struct RawMpvVideoParams {
    #[serde(default)]
    w: Option<u32>,
    #[serde(default)]
    h: Option<u32>,
    #[serde(default)]
    primaries: Option<String>,
    #[serde(default)]
    gamma: Option<String>,
}

/// Extract `(resolution, hdr_mode)` from libmpv's `video-params` JSON string.
pub fn parse_mpv_video_params(json: &str) -> (Option<String>, Option<String>) {
    let params: RawMpvVideoParams = match serde_json::from_str(json) {
        Ok(p) => p,
        Err(_) => return (None, None),
    };

    let resolution = match (params.w, params.h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some(format!("{w}x{h}")),
        _ => None,
    };

    let hdr_mode = match (params.primaries.as_deref(), params.gamma.as_deref()) {
        (_, Some("pq")) => Some("HDR10".to_string()),
        (_, Some("hlg")) => Some("HLG".to_string()),
        (Some("bt.2020"), _) => Some("BT.2020".to_string()),
        _ => None,
    };

    (resolution, hdr_mode)
}

/// Recorded state exposed by `MockMpvBackend` for unit tests.
#[derive(Debug, Clone, Default)]
pub struct MockMpvState {
    pub initialized: bool,
    pub available: bool,
    pub wid: Option<i64>,
    pub last_url: Option<String>,
    pub last_start_pos_sec: Option<f64>,
    pub http_headers: Vec<String>,
    pub external_subtitles: Vec<(String, Option<String>, Option<String>)>,
    pub operations_log: Vec<String>,
    pub load_count: usize,
    pub fail_next_loads: usize,
    pub paused: bool,
    pub last_seek_sec: Option<f64>,
    pub audio_track: Option<i64>,
    pub subtitle_track: Option<i64>,
    pub volume_pct: f64,
    pub muted: bool,
    pub speed: f64,
    pub zoom_mode: VideoZoomMode,
    pub zoom_properties: Option<ZoomProperties>,
    pub stopped: bool,
    pub terminated: bool,
    pub tracks: Vec<PlaybackTrack>,
}

/// Deterministic mock backend for testing `MpvPlayerController` without a display or media server.
pub struct MockMpvBackend {
    state: Arc<Mutex<MockMpvState>>,
    event_tx: Mutex<Option<mpsc::UnboundedSender<MpvBackendEvent>>>,
}

impl Default for MockMpvBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockMpvBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(MockMpvState {
                available: true,
                volume_pct: 100.0,
                speed: 1.0,
                ..Default::default()
            })),
            event_tx: Mutex::new(None),
        }
    }

    pub fn snapshot(&self) -> MockMpvState {
        self.state.lock().clone()
    }

    pub fn set_available(&self, available: bool) {
        self.state.lock().available = available;
    }

    pub fn set_fail_next_loads(&self, count: usize) {
        self.state.lock().fail_next_loads = count;
    }

    pub fn set_tracks(&self, tracks: Vec<PlaybackTrack>) {
        self.state.lock().tracks = tracks;
    }

    pub fn emit_event(&self, event: MpvBackendEvent) {
        if let Some(tx) = self.event_tx.lock().as_ref() {
            let _ = tx.send(event);
        }
    }
}

impl MpvBackend for MockMpvBackend {
    fn initialize(&self, event_tx: mpsc::UnboundedSender<MpvBackendEvent>) -> Result<(), MpvError> {
        let mut st = self.state.lock();
        if !st.available {
            return Err(MpvError::LibraryNotFound {
                tried: "mock".to_string(),
            });
        }
        st.initialized = true;
        st.terminated = false;
        *self.event_tx.lock() = Some(event_tx);
        Ok(())
    }

    fn attach_wid(&self, wid: i64) -> Result<(), MpvError> {
        self.state.lock().wid = Some(wid);
        Ok(())
    }

    fn set_http_headers(&self, headers: &[String]) -> Result<(), MpvError> {
        let mut st = self.state.lock();
        st.http_headers = headers.to_vec();
        st.operations_log.push("set_http_headers".to_string());
        Ok(())
    }

    fn add_external_subtitle(
        &self,
        url: &str,
        title: Option<&str>,
        language: Option<&str>,
    ) -> Result<(), MpvError> {
        let mut st = self.state.lock();
        st.external_subtitles.push((
            url.to_string(),
            title.map(str::to_string),
            language.map(str::to_string),
        ));
        st.operations_log.push(format!("sub-add:{url}"));
        Ok(())
    }

    fn load_url(&self, url: &str, start_pos_sec: Option<f64>) -> Result<(), MpvError> {
        let mut st = self.state.lock();
        st.load_count += 1;
        st.operations_log.push("load_url".to_string());
        if st.fail_next_loads > 0 {
            st.fail_next_loads -= 1;
            return Err(MpvError::ApiError {
                code: -13,
                message: "mock load failure".to_string(),
            });
        }
        st.last_url = Some(url.to_string());
        st.last_start_pos_sec = start_pos_sec;
        st.paused = false;
        st.stopped = false;
        Ok(())
    }

    fn set_pause(&self, paused: bool) -> Result<(), MpvError> {
        self.state.lock().paused = paused;
        Ok(())
    }

    fn seek_to_sec(&self, position_sec: f64) -> Result<(), MpvError> {
        self.state.lock().last_seek_sec = Some(position_sec.max(0.0));
        Ok(())
    }

    fn set_audio_track(&self, track_id: i64) -> Result<(), MpvError> {
        let mut st = self.state.lock();
        st.audio_track = Some(track_id);
        st.operations_log.push(format!("aid:{track_id}"));
        Ok(())
    }

    fn set_subtitle_track(&self, track_id: Option<i64>) -> Result<(), MpvError> {
        let mut st = self.state.lock();
        st.subtitle_track = track_id;
        st.operations_log.push(match track_id {
            Some(id) => format!("sid:{id}"),
            None => "sid:no".to_string(),
        });
        Ok(())
    }

    fn set_volume(&self, volume_pct: f64) -> Result<(), MpvError> {
        self.state.lock().volume_pct = volume_pct.clamp(0.0, 100.0);
        Ok(())
    }

    fn set_muted(&self, muted: bool) -> Result<(), MpvError> {
        self.state.lock().muted = muted;
        Ok(())
    }

    fn set_speed(&self, speed: f64) -> Result<(), MpvError> {
        self.state.lock().speed = speed.clamp(0.25, 4.0);
        Ok(())
    }

    fn set_zoom(&self, mode: VideoZoomMode) -> Result<(), MpvError> {
        let mut st = self.state.lock();
        st.zoom_mode = mode;
        st.zoom_properties = Some(zoom_mode_properties(mode));
        Ok(())
    }

    fn stop(&self) -> Result<(), MpvError> {
        let mut st = self.state.lock();
        st.stopped = true;
        st.paused = false;
        Ok(())
    }

    fn terminate(&self) {
        let mut st = self.state.lock();
        st.terminated = true;
        st.initialized = false;
        self.event_tx.lock().take();
    }

    fn get_tracks(&self) -> Vec<PlaybackTrack> {
        self.state.lock().tracks.clone()
    }

    fn is_available(&self) -> bool {
        self.state.lock().available
    }
}

#[cfg(test)]
mod tests {
    use super::desktop_init_options;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_desktop_init_options_force_x11egl_and_vaapi_first() {
        let opts = desktop_init_options(false);
        assert!(opts.contains(&("vo", "gpu")));
        assert!(opts.contains(&("gpu-context", "x11egl")));
        assert!(opts.contains(&("hwdec", "vaapi,auto-safe")));

        let headless = desktop_init_options(true);
        assert!(headless.contains(&("vo", "null")));
        assert!(!headless.iter().any(|(k, _)| *k == "gpu-context"));
    }
}
