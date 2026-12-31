use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::engine::{
    parse_mpv_selected_tracks, parse_mpv_track_list, parse_mpv_track_telemetry,
    parse_mpv_video_params, MpvBackend, MpvBackendEvent, MpvPropertyValue, RealMpvBackend,
};
use crate::ffi::{
    MpvError, MPV_END_FILE_REASON_EOF, MPV_END_FILE_REASON_ERROR, MPV_END_FILE_REASON_QUIT,
    MPV_END_FILE_REASON_REDIRECT, MPV_END_FILE_REASON_STOP,
};
use crate::types::{
    ActiveSubtitleRenderMode, ExternalSubtitle, LiveChannelEpg, PlaybackRequest,
    PlaybackSegmentMarker, PlaybackTrack, PlaybackTrackType, PlayerControllerSnapshot,
    PlayerEngineKind, PlayerLifecycleState, PlayerTelemetry, VideoZoomMode,
};

/// Default Live TV reconnect backoff intervals in milliseconds (3 attempts).
pub const LIVE_RECONNECT_BACKOFF_MS: [u64; 3] = [1000, 2500, 5000];

fn is_original_language_pref(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "original" | "orig")
}

fn is_off_language_pref(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "off" | "none" | "no")
}

fn language_aliases(pref_lower: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match pref_lower {
        "es" | "spa" | "spanish" | "español" | "espanol" | "latino" | "castellano" => (
            &["es", "spa"],
            &["spanish", "español", "espanol", "latino", "castellano"],
        ),
        "en" | "eng" | "english" | "inglés" | "ingles" => (
            &["en", "eng"],
            &["english", "inglés", "ingles"],
        ),
        "ja" | "jpn" | "japanese" | "japonés" | "japones" => (
            &["ja", "jpn"],
            &["japanese", "japonés", "japones"],
        ),
        "fr" | "fra" | "fre" | "french" | "francés" | "frances" => (
            &["fr", "fra", "fre"],
            &["french", "francés", "frances"],
        ),
        "pt" | "por" | "portuguese" | "portugués" | "portugues" => (
            &["pt", "por"],
            &["portuguese", "portugués", "portugues"],
        ),
        "de" | "deu" | "ger" | "german" | "alemán" | "aleman" => (
            &["de", "deu", "ger"],
            &["german", "alemán", "aleman"],
        ),
        "it" | "ita" | "italian" | "italiano" => (
            &["it", "ita"],
            &["italian", "italiano"],
        ),
        "ko" | "kor" | "korean" | "coreano" => (
            &["ko", "kor"],
            &["korean", "coreano"],
        ),
        "zh" | "zho" | "chi" | "chinese" | "chino" => (
            &["zh", "zho", "chi"],
            &["chinese", "chino"],
        ),
        _ => (&[], &[]),
    }
}

fn lang_tag_matches_code(raw_tag: &str, code: &str) -> bool {
    let tag = raw_tag.trim().to_lowercase();
    if tag.is_empty() {
        return false;
    }
    if tag == code {
        return true;
    }
    let base = tag.split(['-', '_', '.']).next().unwrap_or(&tag);
    base == code
}

fn track_matches_language(pref: &str, track: &PlaybackTrack) -> bool {
    let pref_lower = pref.trim().to_lowercase();
    if pref_lower.is_empty() {
        return false;
    }
    let (codes, words) = language_aliases(&pref_lower);
    let label_lower = track.label.to_lowercase();

    if !codes.is_empty() || !words.is_empty() {
        if let Some(ref lang) = track.language {
            if codes.iter().any(|c| lang_tag_matches_code(lang, c)) {
                return true;
            }
            let lang_lower = lang.trim().to_lowercase();
            if words.iter().any(|w| lang_lower.contains(w)) {
                return true;
            }
        }
        if words.iter().any(|w| label_lower.contains(w)) {
            return true;
        }
        return false;
    }

    if let Some(ref lang) = track.language {
        if lang_tag_matches_code(lang, &pref_lower) {
            return true;
        }
    }
    pref_lower.len() >= 4 && label_lower.contains(&pref_lower)
}

/// Match the best audio track index for a preferred language string.
///
/// Returns `None` if `preferred_lang` is empty, `"original"`, or no audio track matches.
pub fn match_preferred_audio_track(tracks: &[PlaybackTrack], preferred_lang: &str) -> Option<i64> {
    let pref = preferred_lang.trim();
    if pref.is_empty() || is_original_language_pref(pref) {
        return None;
    }
    let matches: Vec<&PlaybackTrack> = tracks
        .iter()
        .filter(|t| t.track_type == PlaybackTrackType::Audio && track_matches_language(pref, t))
        .collect();
    if matches.is_empty() {
        return None;
    }
    matches
        .iter()
        .find(|t| t.is_default == Some(true))
        .or_else(|| matches.first())
        .map(|t| t.index)
}

/// Match the best subtitle track selection for a preferred language string.
///
/// - Returns `Some(None)` when `preferred_lang` is `"off"` (explicitly disable subtitles).
/// - Returns `Some(Some(index))` when a matching subtitle track is found (preferring non-forced).
/// - Returns `None` when `preferred_lang` is empty, `"original"`, or no track matches yet.
pub fn match_preferred_subtitle_track(
    tracks: &[PlaybackTrack],
    preferred_lang: &str,
) -> Option<Option<i64>> {
    let pref = preferred_lang.trim();
    if pref.is_empty() || is_original_language_pref(pref) {
        return None;
    }
    if is_off_language_pref(pref) {
        return Some(None);
    }
    let matches: Vec<&PlaybackTrack> = tracks
        .iter()
        .filter(|t| t.track_type == PlaybackTrackType::Subtitle && track_matches_language(pref, t))
        .collect();
    if matches.is_empty() {
        return None;
    }
    let non_forced: Vec<&PlaybackTrack> = matches
        .iter()
        .copied()
        .filter(|t| t.is_forced != Some(true))
        .collect();
    let pool = if !non_forced.is_empty() {
        non_forced
    } else {
        matches
    };
    pool.iter()
        .find(|t| t.is_default == Some(true))
        .or_else(|| pool.first())
        .map(|t| Some(t.index))
}

/// Resolve the active segment (`INTRO`/`OUTRO`) for a given playback position.
///
/// Uses a half-open range `[start_ms, end_ms)` so seeking to `end_ms` clears
/// `active_segment` immediately.
pub fn resolve_active_segment(
    segments: &[PlaybackSegmentMarker],
    position_ms: u64,
) -> Option<PlaybackSegmentMarker> {
    segments
        .iter()
        .find(|seg| position_ms >= seg.start_ms && position_ms < seg.end_ms)
        .copied()
}

struct ControllerState {
    current_request: Option<PlaybackRequest>,
    segments: Vec<PlaybackSegmentMarker>,
    zoom_mode: VideoZoomMode,
    disposed: bool,
    manual_stop: bool,
    pending_external_subtitles: Vec<ExternalSubtitle>,
    pending_audio_track_index: Option<i64>,
    pending_subtitle_track_index: Option<Option<i64>>,
    auto_select_audio_lang: Option<String>,
    auto_select_subtitle_lang: Option<String>,
    reconnect_backoff_ms: [u64; 3],
    reconnect_attempt: usize,
    reconnect_gen: u64,
    event_loop_started: bool,
    event_task: Option<JoinHandle<()>>,
    reconnect_task: Option<JoinHandle<()>>,
}

struct ControllerInner {
    backend: Arc<dyn MpvBackend>,
    snapshot: Arc<RwLock<PlayerControllerSnapshot>>,
    tx: broadcast::Sender<PlayerControllerSnapshot>,
    state: Mutex<ControllerState>,
}

impl ControllerInner {
    fn emit(&self, mutate: impl FnOnce(&mut PlayerControllerSnapshot)) {
        let updated = {
            let mut snap = self.snapshot.write();
            mutate(&mut snap);
            snap.clone()
        };
        let _ = self.tx.send(updated);
    }

    fn cancel_reconnect(&self) {
        let task = {
            let mut st = self.state.lock();
            st.reconnect_gen = st.reconnect_gen.wrapping_add(1);
            st.reconnect_task.take()
        };
        if let Some(handle) = task {
            handle.abort();
        }
    }

    fn spawn_live_tv_watchdog(self: &Arc<Self>, initial_reason: String) {
        let (request, backoff_ms, start_attempt, gen) = {
            let mut st = self.state.lock();
            if st.disposed || st.manual_stop {
                return;
            }
            let req = match st.current_request.clone() {
                Some(r) if r.is_live_tv => r,
                _ => return,
            };
            // Avoid spawning duplicate concurrent watchdog tasks.
            if st.reconnect_task.is_some() {
                return;
            }
            let gen = st.reconnect_gen.wrapping_add(1);
            st.reconnect_gen = gen;
            (req, st.reconnect_backoff_ms, st.reconnect_attempt, gen)
        };

        let inner = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let mut attempt = start_attempt;
            while attempt < backoff_ms.len() {
                let delay_ms = backoff_ms[attempt];
                attempt += 1;
                {
                    let mut st = inner.state.lock();
                    if st.disposed || st.manual_stop || st.reconnect_gen != gen {
                        st.reconnect_task = None;
                        return;
                    }
                    st.reconnect_attempt = attempt;
                }

                inner.emit(|snap| {
                    snap.state = PlayerLifecycleState::Buffering;
                    snap.is_buffering = true;
                    snap.is_playing = false;
                    snap.telemetry.reconnect_count = snap.telemetry.reconnect_count.saturating_add(1);
                    snap.error_message = None;
                });

                debug!(
                    "Live TV reconnect attempt {}/{} in {}ms (reason: {})",
                    attempt,
                    backoff_ms.len(),
                    delay_ms,
                    initial_reason
                );

                tokio::time::sleep(Duration::from_millis(delay_ms)).await;

                {
                    let st = inner.state.lock();
                    if st.disposed || st.manual_stop || st.reconnect_gen != gen {
                        return;
                    }
                }

                let _ = inner.backend.set_http_headers(&request.http_headers);
                match inner.backend.load_url(&request.source_url, None) {
                    Ok(()) => {
                        let mut st = inner.state.lock();
                        if st.reconnect_gen == gen {
                            st.reconnect_task = None;
                        }
                        return;
                    }
                    Err(err) => {
                        warn!(
                            "Live TV reconnect attempt {}/{} failed: {}",
                            attempt,
                            backoff_ms.len(),
                            err
                        );
                    }
                }
            }

            {
                let mut st = inner.state.lock();
                if st.disposed || st.manual_stop || st.reconnect_gen != gen {
                    return;
                }
                st.reconnect_task = None;
            }

            inner.emit(|snap| {
                snap.state = PlayerLifecycleState::Error;
                snap.is_buffering = false;
                snap.is_playing = false;
                snap.error_message = Some(format!(
                    "Live TV stream failed after {} reconnect attempts ({initial_reason})",
                    backoff_ms.len()
                ));
            });
        });

        let mut st = self.state.lock();
        if st.reconnect_gen == gen {
            st.reconnect_task = Some(handle);
        } else {
            handle.abort();
        }
    }

    fn apply_auto_track_selection(
        &self,
        all_tracks: &[PlaybackTrack],
    ) -> (Option<i64>, Option<Option<i64>>) {
        let has_audio = all_tracks
            .iter()
            .any(|t| t.track_type == PlaybackTrackType::Audio);
        let has_sub = all_tracks
            .iter()
            .any(|t| t.track_type == PlaybackTrackType::Subtitle);

        let (chosen_audio, chosen_sub) = {
            let mut st = self.state.lock();
            if st.disposed || st.manual_stop {
                return (None, None);
            }

            let audio = if has_audio {
                if let Some(ref lang) = st.auto_select_audio_lang.take() {
                    match_preferred_audio_track(all_tracks, lang)
                } else {
                    None
                }
            } else {
                None
            };

            let sub = if has_sub {
                if let Some(lang) = st.auto_select_subtitle_lang.clone() {
                    let matched = match_preferred_subtitle_track(all_tracks, &lang);
                    if matched.is_some() {
                        st.auto_select_subtitle_lang = None;
                    }
                    matched
                } else {
                    None
                }
            } else {
                None
            };

            (audio, sub)
        };

        if let Some(aid) = chosen_audio {
            if let Err(err) = self.backend.set_audio_track(aid) {
                warn!("failed to apply auto-selected audio track {aid}: {err}");
            }
        }
        if let Some(sid) = chosen_sub {
            if let Err(err) = self.backend.set_subtitle_track(sid) {
                warn!("failed to apply auto-selected subtitle track {sid:?}: {err}");
            }
        }

        (chosen_audio, chosen_sub)
    }

    fn handle_backend_event(self: &Arc<Self>, ev: MpvBackendEvent) {
        match ev {
            MpvBackendEvent::StartFile => {
                self.emit(|snap| {
                    snap.state = PlayerLifecycleState::Loading;
                    snap.is_buffering = true;
                    snap.is_playing = false;
                    snap.error_message = None;
                });
            }
            MpvBackendEvent::FileLoaded => {
                let (ext_subs, pending_audio, pending_sub, manual_stop) = {
                    let mut st = self.state.lock();
                    (
                        std::mem::take(&mut st.pending_external_subtitles),
                        st.pending_audio_track_index.take(),
                        st.pending_subtitle_track_index.take(),
                        st.manual_stop,
                    )
                };

                if !manual_stop {
                    for sub in &ext_subs {
                        if let Err(err) = self.backend.add_external_subtitle(
                            &sub.url,
                            sub.title.as_deref(),
                            sub.language.as_deref(),
                        ) {
                            warn!("failed to add external subtitle {}: {}", sub.url, err);
                        }
                    }
                    if let Some(aid) = pending_audio {
                        if let Err(err) = self.backend.set_audio_track(aid) {
                            warn!("failed to apply initial audio track {aid}: {err}");
                        }
                    }
                    if let Some(sid) = pending_sub {
                        if let Err(err) = self.backend.set_subtitle_track(sid) {
                            warn!("failed to apply initial subtitle track {sid:?}: {err}");
                        }
                    }
                }

                let tracks = self.backend.get_tracks();
                let (auto_audio, auto_sub) = self.apply_auto_track_selection(&tracks);
                let audio_tracks: Vec<_> = tracks
                    .iter()
                    .filter(|t| t.track_type == PlaybackTrackType::Audio)
                    .cloned()
                    .collect();
                let subtitle_tracks: Vec<_> = tracks
                    .iter()
                    .filter(|t| t.track_type == PlaybackTrackType::Subtitle)
                    .cloned()
                    .collect();

                self.emit(|snap| {
                    if snap.state != PlayerLifecycleState::Paused {
                        snap.state = PlayerLifecycleState::Ready;
                    }
                    snap.is_buffering = false;
                    snap.error_message = None;
                    if !audio_tracks.is_empty() || !subtitle_tracks.is_empty() {
                        snap.audio_tracks = audio_tracks;
                        snap.subtitle_tracks = subtitle_tracks;
                    }
                    if let Some(aid) = auto_audio {
                        snap.active_audio_track_index = Some(aid);
                    }
                    if let Some(sid) = auto_sub {
                        snap.active_subtitle_track_index = sid;
                        snap.telemetry.subtitle_render_mode = if sid.is_some() {
                            ActiveSubtitleRenderMode::NativeText
                        } else {
                            ActiveSubtitleRenderMode::Off
                        };
                    }
                });
            }
            MpvBackendEvent::Seek => {
                debug!("mpv seek initiated");
            }
            MpvBackendEvent::PlaybackRestart => {
                self.state.lock().reconnect_attempt = 0;
                self.emit(|snap| {
                    if !matches!(
                        snap.state,
                        PlayerLifecycleState::Idle
                            | PlayerLifecycleState::Paused
                            | PlayerLifecycleState::Ended
                            | PlayerLifecycleState::Error
                    ) {
                        snap.state = PlayerLifecycleState::Playing;
                        snap.is_playing = true;
                    }
                    snap.is_buffering = false;
                });
            }
            MpvBackendEvent::Shutdown => {
                self.emit(|snap| {
                    snap.state = PlayerLifecycleState::Idle;
                    snap.is_playing = false;
                    snap.is_buffering = false;
                });
            }
            MpvBackendEvent::LogMessage {
                level,
                prefix,
                text,
            } => {
                let trimmed = text.trim_end();
                if matches!(level.as_str(), "fatal" | "error" | "warn") {
                    warn!("[mpv/{level}] {prefix}: {trimmed}");
                } else {
                    debug!("[mpv/{level}] {prefix}: {trimmed}");
                }
            }
            MpvBackendEvent::EndFile { reason, error } => {
                let (manual_stop, is_live_tv) = {
                    let st = self.state.lock();
                    (
                        st.manual_stop,
                        st.current_request
                            .as_ref()
                            .map(|r| r.is_live_tv)
                            .unwrap_or(false),
                    )
                };

                if manual_stop
                    || reason == MPV_END_FILE_REASON_STOP
                    || reason == MPV_END_FILE_REASON_QUIT
                    || reason == MPV_END_FILE_REASON_REDIRECT
                {
                    return;
                }

                if is_live_tv
                    && (reason == MPV_END_FILE_REASON_ERROR || reason == MPV_END_FILE_REASON_EOF)
                {
                    let reason_label = if reason == MPV_END_FILE_REASON_ERROR {
                        format!("mpv error {error}")
                    } else {
                        "stream EOF".to_string()
                    };
                    self.spawn_live_tv_watchdog(reason_label);
                    return;
                }

                if reason == MPV_END_FILE_REASON_EOF {
                    self.emit(|snap| {
                        snap.state = PlayerLifecycleState::Ended;
                        snap.is_playing = false;
                        snap.is_buffering = false;
                    });
                } else if reason == MPV_END_FILE_REASON_ERROR {
                    self.emit(|snap| {
                        snap.state = PlayerLifecycleState::Error;
                        snap.is_playing = false;
                        snap.is_buffering = false;
                        snap.error_message = Some(format!("Playback error (code {error})"));
                    });
                }
            }
            MpvBackendEvent::PropertyChanged { name, value } => {
                self.handle_property_change(&name, value);
            }
        }
    }

    fn handle_property_change(&self, name: &str, value: MpvPropertyValue) {
        let segments = self.state.lock().segments.clone();
        match (name, value) {
            ("time-pos", MpvPropertyValue::Double(sec)) if sec.is_finite() => {
                let pos_ms = (sec.max(0.0) * 1000.0).round() as u64;
                let active_segment = resolve_active_segment(&segments, pos_ms);
                self.emit(|snap| {
                    snap.position_ms = pos_ms;
                    snap.active_segment = active_segment;
                });
            }
            ("duration", MpvPropertyValue::Double(sec)) if sec.is_finite() => {
                let dur_ms = (sec.max(0.0) * 1000.0).round() as u64;
                self.emit(|snap| {
                    snap.duration_ms = dur_ms;
                });
            }
            ("pause", MpvPropertyValue::Flag(paused)) => {
                self.emit(|snap| {
                    if !matches!(
                        snap.state,
                        PlayerLifecycleState::Idle
                            | PlayerLifecycleState::Ended
                            | PlayerLifecycleState::Error
                    ) {
                        if paused {
                            snap.state = PlayerLifecycleState::Paused;
                            snap.is_playing = false;
                        } else if !snap.is_buffering {
                            snap.state = PlayerLifecycleState::Playing;
                            snap.is_playing = true;
                        }
                    }
                });
            }
            ("paused-for-cache", MpvPropertyValue::Flag(buffering)) => {
                self.emit(|snap| {
                    snap.is_buffering = buffering;
                    if !matches!(
                        snap.state,
                        PlayerLifecycleState::Idle
                            | PlayerLifecycleState::Ended
                            | PlayerLifecycleState::Error
                    ) {
                        if buffering {
                            snap.state = PlayerLifecycleState::Buffering;
                        } else if snap.is_playing {
                            snap.state = PlayerLifecycleState::Playing;
                        }
                    }
                });
            }
            ("demuxer-cache-duration", MpvPropertyValue::Double(sec)) if sec.is_finite() => {
                let ahead = sec.max(0.0);
                let ahead_ms = (ahead * 1000.0).round() as u64;
                self.emit(|snap| {
                    snap.telemetry.buffer_ahead_sec = ahead;
                    snap.buffered_ms = snap.position_ms.saturating_add(ahead_ms);
                });
            }
            ("track-list", MpvPropertyValue::String(json)) => {
                let all_tracks = parse_mpv_track_list(&json);
                let (selected_audio, selected_sub) = parse_mpv_selected_tracks(&json);
                let (auto_audio, auto_sub) = self.apply_auto_track_selection(&all_tracks);
                let (codec_video, codec_audio, audio_channels, track_resolution) =
                    parse_mpv_track_telemetry(&json);
                let audio_tracks = all_tracks
                    .iter()
                    .filter(|t| t.track_type == PlaybackTrackType::Audio)
                    .cloned()
                    .collect();
                let subtitle_tracks = all_tracks
                    .iter()
                    .filter(|t| t.track_type == PlaybackTrackType::Subtitle)
                    .cloned()
                    .collect();
                self.emit(|snap| {
                    snap.audio_tracks = audio_tracks;
                    snap.subtitle_tracks = subtitle_tracks;
                    if let Some(aid) = auto_audio.or(selected_audio) {
                        snap.active_audio_track_index = Some(aid);
                    }
                    let resolved_sub = match auto_sub {
                        Some(s) => s,
                        None => selected_sub,
                    };
                    snap.active_subtitle_track_index = resolved_sub;
                    snap.telemetry.subtitle_render_mode = if resolved_sub.is_some() {
                        ActiveSubtitleRenderMode::NativeText
                    } else {
                        ActiveSubtitleRenderMode::Off
                    };
                    if snap.telemetry.codec_video.is_none() {
                        snap.telemetry.codec_video = codec_video;
                    }
                    if codec_audio.is_some() {
                        snap.telemetry.codec_audio = codec_audio;
                    }
                    if audio_channels.is_some() {
                        snap.telemetry.audio_channels = audio_channels;
                    }
                    if snap.telemetry.resolution.is_none() && track_resolution.is_some() {
                        snap.telemetry.resolution = track_resolution;
                    }
                });
            }
            ("volume", MpvPropertyValue::Double(pct)) if pct.is_finite() => {
                let normalized = (pct / 100.0).clamp(0.0, 1.0);
                self.emit(|snap| {
                    snap.volume = normalized;
                });
            }
            ("mute", MpvPropertyValue::Flag(muted)) => {
                self.emit(|snap| {
                    snap.is_muted = muted;
                });
            }
            ("speed", MpvPropertyValue::Double(rate)) if rate.is_finite() => {
                self.emit(|snap| {
                    snap.playback_rate = rate;
                });
            }
            ("video-params", MpvPropertyValue::String(json)) => {
                let (resolution, hdr_mode) = parse_mpv_video_params(&json);
                self.emit(|snap| {
                    if resolution.is_some() {
                        snap.telemetry.resolution = resolution;
                    }
                    snap.telemetry.hdr_mode = hdr_mode;
                });
            }
            ("video-codec", MpvPropertyValue::String(codec)) if !codec.trim().is_empty() => {
                self.emit(|snap| {
                    snap.telemetry.codec_video = Some(codec);
                });
            }
            ("audio-codec-name", MpvPropertyValue::String(codec)) if !codec.trim().is_empty() => {
                self.emit(|snap| {
                    snap.telemetry.codec_audio = Some(codec);
                });
            }
            ("file-format", MpvPropertyValue::String(fmt)) if !fmt.trim().is_empty() => {
                self.emit(|snap| {
                    snap.telemetry.container = Some(fmt);
                });
            }
            ("container-fps", MpvPropertyValue::Double(fps)) if fps.is_finite() && fps > 0.0 => {
                self.emit(|snap| {
                    if snap.telemetry.fps.is_none() {
                        snap.telemetry.fps = Some(fps);
                    }
                });
            }
            ("estimated-vf-fps", MpvPropertyValue::Double(fps)) if fps.is_finite() && fps > 0.0 => {
                self.emit(|snap| {
                    snap.telemetry.fps = Some(fps);
                });
            }
            ("video-bitrate", MpvPropertyValue::Double(bps)) if bps.is_finite() => {
                self.emit(|snap| {
                    snap.telemetry.video_bitrate_bps = Some(bps.max(0.0) as u64);
                });
            }
            ("audio-bitrate", MpvPropertyValue::Double(bps)) if bps.is_finite() => {
                self.emit(|snap| {
                    snap.telemetry.audio_bitrate_bps = Some(bps.max(0.0) as u64);
                });
            }
            ("frame-drop-count", MpvPropertyValue::Int64(drops)) => {
                self.emit(|snap| {
                    snap.telemetry.dropped_frames = drops.max(0) as u64;
                });
            }
            ("eof-reached", MpvPropertyValue::Flag(_)) => {
                // Authoritative EOF/error transition arrives via MPV_EVENT_END_FILE.
            }
            _ => {}
        }
    }
}

/// Thread-safe desktop playback controller wrapping an `MpvBackend`.
#[derive(Clone)]
pub struct MpvPlayerController {
    inner: Arc<ControllerInner>,
}

impl MpvPlayerController {
    /// Construct a controller with a custom backend and default Live TV backoff `[1000, 2500, 5000]ms`.
    pub fn new(backend: Arc<dyn MpvBackend>) -> Self {
        Self::with_backoff_ms(backend, LIVE_RECONNECT_BACKOFF_MS)
    }

    /// Construct a controller backed by `RealMpvBackend`.
    pub fn with_real_backend() -> Self {
        Self::new(Arc::new(RealMpvBackend::new()))
    }

    /// Construct a controller with custom Live TV reconnect backoff delays (useful in tests).
    pub fn with_backoff_ms(backend: Arc<dyn MpvBackend>, reconnect_backoff_ms: [u64; 3]) -> Self {
        let (tx, _rx) = broadcast::channel(128);
        let initial_snapshot = PlayerControllerSnapshot::default();
        Self {
            inner: Arc::new(ControllerInner {
                backend,
                snapshot: Arc::new(RwLock::new(initial_snapshot)),
                tx,
                state: Mutex::new(ControllerState {
                    current_request: None,
                    segments: Vec::new(),
                    zoom_mode: VideoZoomMode::Contain,
                    disposed: false,
                    manual_stop: false,
                    pending_external_subtitles: Vec::new(),
                    pending_audio_track_index: None,
                    pending_subtitle_track_index: None,
                    auto_select_audio_lang: None,
                    auto_select_subtitle_lang: None,
                    reconnect_backoff_ms,
                    reconnect_attempt: 0,
                    reconnect_gen: 0,
                    event_loop_started: false,
                    event_task: None,
                    reconnect_task: None,
                }),
            }),
        }
    }

    fn ensure_initialized(&self) -> Result<(), MpvError> {
        let should_init = {
            let st = self.inner.state.lock();
            if st.disposed {
                return Err(MpvError::Disposed);
            }
            !st.event_loop_started
        };

        if !should_init {
            return Ok(());
        }

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        self.inner.backend.initialize(ev_tx)?;

        let inner = Arc::clone(&self.inner);
        let task = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                if inner.state.lock().disposed {
                    break;
                }
                inner.handle_backend_event(ev);
            }
        });

        let mut st = self.inner.state.lock();
        st.event_loop_started = true;
        st.event_task = Some(task);
        Ok(())
    }

    /// Subscribe to snapshot updates.
    pub fn subscribe(&self) -> broadcast::Receiver<PlayerControllerSnapshot> {
        self.inner.tx.subscribe()
    }

    /// Get the current immutable playback snapshot.
    pub fn get_snapshot(&self) -> PlayerControllerSnapshot {
        self.inner.snapshot.read().clone()
    }

    /// Get a clone of the currently loaded playback request, if any.
    pub fn current_request(&self) -> Option<PlaybackRequest> {
        self.inner.state.lock().current_request.clone()
    }

    /// Attach a native window handle ID (`wid`) for embedded `vo=gpu` video rendering.
    pub fn attach_wid(&self, wid: i64) -> Result<(), MpvError> {
        if self.inner.state.lock().disposed {
            return Err(MpvError::Disposed);
        }
        self.inner.backend.attach_wid(wid)
    }

    /// Update the live channel EPG metadata in the snapshot.
    pub fn set_live_channel_epg(&self, epg: Option<LiveChannelEpg>) {
        self.inner.emit(|snap| {
            snap.live_channel_epg = epg;
        });
    }

    /// Load a media item or Live TV stream.
    pub async fn load(&self, request: PlaybackRequest) -> Result<(), MpvError> {
        self.inner.cancel_reconnect();
        if let Err(err) = self.ensure_initialized() {
            self.inner.emit(|snap| {
                snap.state = PlayerLifecycleState::Error;
                snap.is_buffering = false;
                snap.is_playing = false;
                snap.error_message = Some(err.to_string());
            });
            return Err(err);
        }

        let start_pos_ms = if request.is_live_tv {
            0
        } else {
            request.start_position_ms.unwrap_or(0)
        };
        let start_pos_sec = if start_pos_ms > 0 {
            Some(start_pos_ms as f64 / 1000.0)
        } else {
            None
        };

        let is_live_tv = request.is_live_tv;
        let duration_ms = request.duration_ms.unwrap_or(0);
        let audio_track = request.audio_track_index;
        let subtitle_track = request.subtitle_track_index;
        let auto_audio_lang = if audio_track.is_none() {
            request
                .preferred_audio_language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_original_language_pref(s))
                .map(str::to_string)
        } else {
            None
        };
        let (pending_subtitle, auto_subtitle_lang) = if subtitle_track.is_some() {
            (Some(subtitle_track), None)
        } else if let Some(pref_sub) = request
            .preferred_subtitle_language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if is_off_language_pref(pref_sub) {
                (Some(None), None)
            } else if is_original_language_pref(pref_sub) {
                (None, None)
            } else {
                (None, Some(pref_sub.to_string()))
            }
        } else {
            (Some(None), None)
        };
        let source_url = request.source_url.clone();
        let http_headers = request.http_headers.clone();
        let external_subtitles = request.external_subtitles.clone();
        let active_segment = resolve_active_segment(&request.segments, start_pos_ms);

        {
            let mut st = self.inner.state.lock();
            st.segments = request.segments.clone();
            st.current_request = Some(request);
            st.manual_stop = false;
            st.reconnect_attempt = 0;
            st.pending_external_subtitles = external_subtitles;
            st.pending_audio_track_index = audio_track;
            st.pending_subtitle_track_index = pending_subtitle;
            st.auto_select_audio_lang = auto_audio_lang;
            st.auto_select_subtitle_lang = auto_subtitle_lang;
        }

        self.inner.emit(|snap| {
            snap.state = PlayerLifecycleState::Loading;
            snap.is_playing = false;
            snap.is_buffering = true;
            snap.is_live_tv = is_live_tv;
            snap.position_ms = start_pos_ms;
            snap.duration_ms = duration_ms;
            snap.buffered_ms = start_pos_ms;
            snap.active_audio_track_index = audio_track;
            snap.active_subtitle_track_index = subtitle_track;
            snap.audio_tracks.clear();
            snap.subtitle_tracks.clear();
            snap.active_subtitle_cue = None;
            snap.active_segment = active_segment;
            snap.error_message = None;
            snap.is_blocked_by_concurrent_limit = Some(false);
            snap.telemetry = PlayerTelemetry {
                engine: PlayerEngineKind::LibmpvDesktop,
                subtitle_render_mode: if subtitle_track.is_some() {
                    ActiveSubtitleRenderMode::NativeText
                } else {
                    ActiveSubtitleRenderMode::Off
                },
                reconnect_count: 0,
                ..Default::default()
            };
        });

        if let Err(err) = self.inner.backend.set_http_headers(&http_headers) {
            warn!("failed to set mpv http-header-fields: {err}");
        }

        if let Err(err) = self.inner.backend.load_url(&source_url, start_pos_sec) {
            {
                let mut st = self.inner.state.lock();
                st.pending_external_subtitles.clear();
                st.pending_audio_track_index = None;
                st.pending_subtitle_track_index = None;
                st.auto_select_audio_lang = None;
                st.auto_select_subtitle_lang = None;
            }
            self.inner.emit(|snap| {
                snap.state = PlayerLifecycleState::Error;
                snap.is_buffering = false;
                snap.is_playing = false;
                snap.error_message = Some(err.to_string());
            });
            return Err(err);
        }

        Ok(())
    }

    pub async fn play(&self) -> Result<(), MpvError> {
        if self.inner.state.lock().disposed {
            return Err(MpvError::Disposed);
        }
        self.inner.backend.set_pause(false)?;
        self.inner.emit(|snap| {
            if !matches!(
                snap.state,
                PlayerLifecycleState::Idle
                    | PlayerLifecycleState::Ended
                    | PlayerLifecycleState::Error
            ) {
                snap.state = PlayerLifecycleState::Playing;
                snap.is_playing = true;
                snap.is_buffering = false;
            }
        });
        Ok(())
    }

    pub async fn pause(&self) -> Result<(), MpvError> {
        if self.inner.state.lock().disposed {
            return Err(MpvError::Disposed);
        }
        self.inner.backend.set_pause(true)?;
        self.inner.emit(|snap| {
            if !matches!(
                snap.state,
                PlayerLifecycleState::Idle
                    | PlayerLifecycleState::Ended
                    | PlayerLifecycleState::Error
            ) {
                snap.state = PlayerLifecycleState::Paused;
                snap.is_playing = false;
            }
        });
        Ok(())
    }

    pub async fn toggle_play_pause(&self) -> Result<(), MpvError> {
        let is_playing = self.inner.snapshot.read().is_playing;
        if is_playing {
            self.pause().await
        } else {
            self.play().await
        }
    }

    pub async fn stop(&self) -> Result<(), MpvError> {
        self.inner.cancel_reconnect();
        {
            let mut st = self.inner.state.lock();
            if st.disposed {
                return Err(MpvError::Disposed);
            }
            st.manual_stop = true;
            st.current_request = None;
            st.segments.clear();
            st.pending_external_subtitles.clear();
            st.pending_audio_track_index = None;
            st.pending_subtitle_track_index = None;
            st.auto_select_audio_lang = None;
            st.auto_select_subtitle_lang = None;
            st.reconnect_attempt = 0;
        }
        let _ = self.inner.backend.stop();
        self.inner.emit(|snap| {
            snap.state = PlayerLifecycleState::Idle;
            snap.is_playing = false;
            snap.is_buffering = false;
            snap.is_live_tv = false;
            snap.position_ms = 0;
            snap.duration_ms = 0;
            snap.buffered_ms = 0;
            snap.active_audio_track_index = None;
            snap.active_subtitle_track_index = None;
            snap.active_segment = None;
            snap.active_subtitle_cue = None;
            snap.audio_tracks.clear();
            snap.subtitle_tracks.clear();
            snap.telemetry = PlayerTelemetry::default();
            snap.error_message = None;
        });
        Ok(())
    }

    pub async fn seek_to(&self, position_ms: u64) -> Result<(), MpvError> {
        let (disposed, segments, duration_ms, is_live_tv) = {
            let st = self.inner.state.lock();
            let snap = self.inner.snapshot.read();
            (st.disposed, st.segments.clone(), snap.duration_ms, snap.is_live_tv)
        };
        if disposed {
            return Err(MpvError::Disposed);
        }
        if is_live_tv {
            return Ok(());
        }
        let clamped_ms = if duration_ms > 0 {
            position_ms.min(duration_ms)
        } else {
            position_ms
        };
        self.inner
            .backend
            .seek_to_sec(clamped_ms as f64 / 1000.0)?;
        let active_segment = resolve_active_segment(&segments, clamped_ms);
        self.inner.emit(|snap| {
            snap.position_ms = clamped_ms;
            snap.active_segment = active_segment;
        });
        Ok(())
    }

    pub async fn seek_by(&self, delta_ms: i64) -> Result<(), MpvError> {
        let cur = self.inner.snapshot.read().position_ms as i128;
        let next = (cur + delta_ms as i128).max(0) as u64;
        self.seek_to(next).await
    }

    pub async fn select_audio_track(&self, index: i64) -> Result<(), MpvError> {
        {
            let mut st = self.inner.state.lock();
            if st.disposed {
                return Err(MpvError::Disposed);
            }
            st.pending_audio_track_index = None;
            st.auto_select_audio_lang = None;
        }
        self.inner.backend.set_audio_track(index)?;
        self.inner.emit(|snap| {
            snap.active_audio_track_index = Some(index);
        });
        Ok(())
    }

    pub async fn select_subtitle_track(&self, index: Option<i64>) -> Result<(), MpvError> {
        {
            let mut st = self.inner.state.lock();
            if st.disposed {
                return Err(MpvError::Disposed);
            }
            st.pending_subtitle_track_index = None;
            st.auto_select_subtitle_lang = None;
        }
        self.inner.backend.set_subtitle_track(index)?;
        self.inner.emit(|snap| {
            snap.active_subtitle_track_index = index;
            snap.telemetry.subtitle_render_mode = if index.is_some() {
                ActiveSubtitleRenderMode::NativeText
            } else {
                ActiveSubtitleRenderMode::Off
            };
        });
        Ok(())
    }

    /// Set normalized volume in `0.0..=1.0` (mapped to `0.0..=100.0` for `mpv`).
    pub fn set_volume(&self, volume: f64) {
        if self.inner.state.lock().disposed {
            return;
        }
        let clamped = volume.clamp(0.0, 1.0);
        let _ = self.inner.backend.set_volume(clamped * 100.0);
        self.inner.emit(|snap| {
            snap.volume = clamped;
        });
    }

    pub fn set_muted(&self, muted: bool) {
        if self.inner.state.lock().disposed {
            return;
        }
        let _ = self.inner.backend.set_muted(muted);
        self.inner.emit(|snap| {
            snap.is_muted = muted;
        });
    }

    pub fn set_playback_rate(&self, rate: f64) {
        if self.inner.state.lock().disposed {
            return;
        }
        let clamped = rate.clamp(0.25, 4.0);
        let _ = self.inner.backend.set_speed(clamped);
        self.inner.emit(|snap| {
            snap.playback_rate = clamped;
        });
    }

    pub async fn set_zoom_mode(&self, mode: VideoZoomMode) -> Result<(), MpvError> {
        if self.inner.state.lock().disposed {
            return Err(MpvError::Disposed);
        }
        self.inner.backend.set_zoom(mode)?;
        self.inner.state.lock().zoom_mode = mode;
        Ok(())
    }

    pub fn get_zoom_mode(&self) -> VideoZoomMode {
        self.inner.state.lock().zoom_mode
    }

    /// Skip the currently active `INTRO` or `OUTRO` segment if one is active.
    pub async fn skip_active_segment(&self) -> Result<(), MpvError> {
        let active = self.inner.snapshot.read().active_segment;
        if let Some(seg) = active {
            self.seek_to(seg.end_ms).await?;
        }
        Ok(())
    }

    /// Pause playback for app suspension (e.g. minimized or locked).
    pub async fn suspend(&self) -> Result<(), MpvError> {
        if self.inner.snapshot.read().is_playing {
            self.pause().await?;
        }
        Ok(())
    }

    /// Force-stop playback due to concurrent stream limit or remote command.
    pub async fn force_stop(&self, reason: Option<String>) -> Result<(), MpvError> {
        self.inner.cancel_reconnect();
        {
            let mut st = self.inner.state.lock();
            if st.disposed {
                return Err(MpvError::Disposed);
            }
            st.manual_stop = true;
            st.current_request = None;
            st.segments.clear();
            st.pending_external_subtitles.clear();
            st.pending_audio_track_index = None;
            st.pending_subtitle_track_index = None;
            st.auto_select_audio_lang = None;
            st.auto_select_subtitle_lang = None;
            st.reconnect_attempt = 0;
        }
        let _ = self.inner.backend.stop();
        self.inner.emit(|snap| {
            snap.state = PlayerLifecycleState::Error;
            snap.is_playing = false;
            snap.is_buffering = false;
            snap.active_segment = None;
            snap.is_blocked_by_concurrent_limit = Some(true);
            snap.error_message = Some(
                reason.unwrap_or_else(|| "Playback stopped by concurrent stream limit".to_string()),
            );
        });
        Ok(())
    }

    /// Clear the concurrent-stream block flag and return to `IDLE`.
    pub fn reset_concurrent_block(&self) {
        self.inner.emit(|snap| {
            snap.is_blocked_by_concurrent_limit = Some(false);
            if snap.state == PlayerLifecycleState::Error {
                snap.state = PlayerLifecycleState::Idle;
                snap.error_message = None;
            }
        });
    }

    /// Permanently dispose the controller, abort tasks, and terminate `libmpv`.
    pub async fn dispose(&self) {
        let (ev_task, rec_task) = {
            let mut st = self.inner.state.lock();
            if st.disposed {
                return;
            }
            st.disposed = true;
            st.manual_stop = true;
            st.reconnect_gen = st.reconnect_gen.wrapping_add(1);
            st.current_request = None;
            st.segments.clear();
            (st.event_task.take(), st.reconnect_task.take())
        };

        if let Some(task) = rec_task {
            task.abort();
        }
        if let Some(task) = ev_task {
            task.abort();
        }

        self.inner.backend.terminate();

        self.inner.emit(|snap| {
            snap.state = PlayerLifecycleState::Idle;
            snap.is_playing = false;
            snap.is_buffering = false;
            snap.active_segment = None;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::MockMpvBackend;

    #[test]
    fn track_list_selected_flags_sync_active_audio_and_subtitles() {
        let controller = MpvPlayerController::new(Arc::new(MockMpvBackend::new()));
        let json_with_selected = r#"[
            {"id":1,"type":"video","codec":"h264","selected":true,"demux-w":1920,"demux-h":1080},
            {"id":1,"type":"audio","codec":"aac","lang":"jpn","selected":true,"demux-channel-count":2},
            {"id":2,"type":"audio","codec":"ac3","lang":"spa","selected":false},
            {"id":1,"type":"sub","lang":"spa","selected":true}
        ]"#;
        controller.inner.handle_property_change(
            "track-list",
            MpvPropertyValue::String(json_with_selected.to_string()),
        );
        let snap = controller.get_snapshot();
        assert_eq!(snap.active_audio_track_index, Some(1));
        assert_eq!(snap.active_subtitle_track_index, Some(1));
        assert_eq!(
            snap.telemetry.subtitle_render_mode,
            ActiveSubtitleRenderMode::NativeText
        );

        let json_sub_off = r#"[
            {"id":1,"type":"audio","codec":"aac","lang":"jpn","selected":true},
            {"id":1,"type":"sub","lang":"spa","selected":false}
        ]"#;
        controller.inner.handle_property_change(
            "track-list",
            MpvPropertyValue::String(json_sub_off.to_string()),
        );
        let snap2 = controller.get_snapshot();
        assert_eq!(snap2.active_audio_track_index, Some(1));
        assert_eq!(snap2.active_subtitle_track_index, None);
        assert_eq!(
            snap2.telemetry.subtitle_render_mode,
            ActiveSubtitleRenderMode::Off
        );
    }
}
