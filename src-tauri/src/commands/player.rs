use std::sync::atomic::Ordering;

use jellyx_jellyfin::{DirectStreamUrlOptions, GetPlaybackInfoOptions, SegmentType};
use jellyx_mpv::{
    ExternalSubtitle, PlaybackRequest, PlaybackSegmentMarker, PlaybackSegmentType,
    PlayerControllerSnapshot, VideoZoomMode,
};
use serde_json::Value;
use tauri::{AppHandle, State};

use crate::commands::system::apply_floating_mini_player;
use crate::state::AppState;
use crate::telemetry::{TelemetryErrorContext, TelemetryPlaybackContext};

fn is_http_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn to_absolute_url(base_url: &str, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_http_url(trimmed) {
        return Some(trimmed.to_string());
    }
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        Some(format!("{base}{trimmed}"))
    } else {
        Some(format!("{base}/{trimmed}"))
    }
}

fn has_header_name(headers: &[String], target_name: &str) -> bool {
    let needle = format!("{}:", target_name.to_ascii_lowercase());
    headers
        .iter()
        .any(|h| h.trim_start().to_ascii_lowercase().starts_with(&needle))
}

fn non_empty_str(opt: &Option<String>) -> Option<&str> {
    opt.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Rewrites Jellyfin external subtitle URLs ending in `/Stream.subrip` to `/Stream.srt`
/// so Jellyfin serves `Content-Type: application/x-subrip` instead of `application/octet-stream`.
pub fn normalize_subtitle_delivery_url(url: &str) -> String {
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (url, None),
    };
    let rewritten = if let Some(prefix) = path.strip_suffix("/Stream.subrip") {
        format!("{prefix}/Stream.srt")
    } else if let Some(prefix) = path.strip_suffix("/stream.subrip") {
        format!("{prefix}/stream.srt")
    } else {
        return url.to_string();
    };
    match query {
        Some(q) => format!("{rewritten}?{q}"),
        None => rewritten,
    }
}

#[tauri::command]
pub fn mpv_get_snapshot(state: State<'_, AppState>) -> PlayerControllerSnapshot {
    state.player.get_snapshot()
}

#[tauri::command]
pub async fn mpv_load(
    state: State<'_, AppState>,
    mut request: PlaybackRequest,
) -> Result<(), String> {
    let my_gen = state.load_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let needs_resolution = !is_http_url(&request.source_url)
        || non_empty_str(&request.media_source_id).is_none()
        || non_empty_str(&request.play_session_id).is_none();

    if needs_resolution {
        let base_url = state.jellyfin.base_url();
        let options = GetPlaybackInfoOptions {
            media_source_id: non_empty_str(&request.media_source_id).map(str::to_string),
            live_stream_id: non_empty_str(&request.live_stream_id).map(str::to_string),
            start_time_ticks: request
                .start_position_ms
                .filter(|&ms| ms > 0)
                .map(|ms| (ms as i64).saturating_mul(10_000)),
            enable_direct_play: Some(true),
            enable_direct_stream: Some(true),
            enable_transcoding: Some(true),
            auto_open_live_stream: Some(request.is_live_tv),
            ..Default::default()
        };

        let playback_info = state
            .jellyfin
            .get_playback_info(&request.item_id, options)
            .await
            .map_err(|e| format!("Failed to resolve playback info for {}: {e}", request.item_id))?;

        if state.load_gen.load(Ordering::SeqCst) != my_gen {
            return Ok(());
        }

        if let Some(session_id) = playback_info
            .get("PlaySessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            request.play_session_id = Some(session_id.to_string());
        }

        let sources = playback_info
            .get("MediaSources")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("No MediaSources returned for item {}", request.item_id))?;

        let selected_source = non_empty_str(&request.media_source_id)
            .and_then(|wanted| {
                sources
                    .iter()
                    .find(|src| src.get("Id").and_then(Value::as_str) == Some(wanted))
            })
            .or_else(|| sources.first())
            .ok_or_else(|| format!("Empty MediaSources returned for item {}", request.item_id))?;

        if let Some(source_id) = selected_source
            .get("Id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            request.media_source_id = Some(source_id.to_string());
        }

        if non_empty_str(&request.live_stream_id).is_none() {
            if let Some(live_id) = selected_source
                .get("LiveStreamId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                request.live_stream_id = Some(live_id.to_string());
            }
        }

        if request.duration_ms.unwrap_or(0) == 0 {
            if let Some(ticks) = selected_source.get("RunTimeTicks").and_then(Value::as_i64) {
                if ticks > 0 {
                    request.duration_ms = Some((ticks / 10_000) as u64);
                }
            }
        }

        // Prefer absolute DirectStreamUrl, else direct stream URL with api_key, else TranscodingUrl.
        let resolved_url = selected_source
            .get("DirectStreamUrl")
            .and_then(Value::as_str)
            .and_then(|u| to_absolute_url(&base_url, u))
            .or_else(|| {
                let source_id = non_empty_str(&request.media_source_id)?;
                let container = selected_source
                    .get("Container")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|c| !c.is_empty() && !c.contains(','))
                    .map(str::to_string);
                state
                    .jellyfin
                    .get_direct_stream_url(
                        &request.item_id,
                        source_id,
                        DirectStreamUrlOptions {
                            container,
                            play_session_id: request.play_session_id.clone(),
                            live_stream_id: request.live_stream_id.clone(),
                            tag: selected_source
                                .get("ETag")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        },
                    )
                    .ok()
            })
            .or_else(|| {
                selected_source
                    .get("TranscodingUrl")
                    .and_then(Value::as_str)
                    .and_then(|u| to_absolute_url(&base_url, u))
            });

        if let Some(url) = resolved_url {
            request.source_url = url;
        } else if !is_http_url(&request.source_url) {
            return Err(format!(
                "Could not resolve a playable HTTP(S) URL for item {}",
                request.item_id
            ));
        }

        // Collect external subtitle streams as absolute URLs.
        if let Some(streams) = selected_source.get("MediaStreams").and_then(Value::as_array) {
            for stream in streams {
                let is_subtitle = stream
                    .get("Type")
                    .and_then(Value::as_str)
                    .map(|t| t.eq_ignore_ascii_case("Subtitle"))
                    .unwrap_or(false);
                let is_external = stream
                    .get("IsExternal")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !is_subtitle || !is_external {
                    continue;
                }
                let Some(abs_url) = stream
                    .get("DeliveryUrl")
                    .and_then(Value::as_str)
                    .and_then(|u| to_absolute_url(&base_url, u))
                    .map(|u| normalize_subtitle_delivery_url(&u))
                else {
                    continue;
                };
                if request.external_subtitles.iter().any(|s| s.url == abs_url) {
                    continue;
                }
                let title = stream
                    .get("DisplayTitle")
                    .or_else(|| stream.get("Title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let language = stream
                    .get("Language")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let codec = stream
                    .get("Codec")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                request.external_subtitles.push(ExternalSubtitle {
                    url: abs_url,
                    title,
                    language,
                    codec,
                });
            }
        }
    }

    // Hydrate preferred audio/subtitle languages from persisted user prefs if not explicitly provided.
    if non_empty_str(&request.preferred_audio_language).is_none()
        || non_empty_str(&request.preferred_subtitle_language).is_none()
    {
        let prefs = state.prefs.load();
        if non_empty_str(&request.preferred_audio_language).is_none()
            && !prefs.preferred_audio_language.trim().is_empty()
        {
            request.preferred_audio_language =
                Some(prefs.preferred_audio_language.trim().to_string());
        }
        if non_empty_str(&request.preferred_subtitle_language).is_none()
            && !prefs.preferred_subtitle_language.trim().is_empty()
        {
            request.preferred_subtitle_language =
                Some(prefs.preferred_subtitle_language.trim().to_string());
        }
    }

    // Load Intro/Outro media segments for VOD playback when not already supplied by caller.
    if !request.is_live_tv && request.segments.is_empty() {
        let mut raw_segments = state.jellyfin.get_media_segments(&request.item_id).await;
        if state.load_gen.load(Ordering::SeqCst) != my_gen {
            return Ok(());
        }
        if raw_segments.is_empty() {
            raw_segments = state
                .jellyfin
                .get_intro_skipper_timestamps(&request.item_id)
                .await;
            if state.load_gen.load(Ordering::SeqCst) != my_gen {
                return Ok(());
            }
        }
        request.segments = raw_segments
            .into_iter()
            .filter_map(|seg| {
                let segment_type = match seg.r#type {
                    SegmentType::Intro => PlaybackSegmentType::Intro,
                    SegmentType::Outro => PlaybackSegmentType::Outro,
                    _ => return None,
                };
                if seg.start_ms < 0 || seg.end_ms <= seg.start_ms {
                    return None;
                }
                Some(PlaybackSegmentMarker {
                    segment_type,
                    start_ms: seg.start_ms as u64,
                    end_ms: seg.end_ms as u64,
                })
            })
            .collect();
    }

    if let Some(token) = state.jellyfin.access_token() {
        if !token.trim().is_empty() && !has_header_name(&request.http_headers, "X-Emby-Token") {
            request
                .http_headers
                .push(format!("X-Emby-Token: {}", token.trim()));
        }
    }

    if state.load_gen.load(Ordering::SeqCst) != my_gen {
        return Ok(());
    }

    let prev_pos = state.player.get_snapshot().position_ms;
    state
        .playback_reporter
        .stop_and_report(Some(prev_pos))
        .await;

    if state.load_gen.load(Ordering::SeqCst) != my_gen {
        return Ok(());
    }

    let pb_item_id = request.item_id.clone();
    let pb_item_name = request.title.clone();

    state
        .video_surface
        .set_layout_and_wait(crate::video_surface::VideoLayoutMode::Docked {
            controls_height: 108,
        });

    let result = state.player.load(request).await.map_err(|e| e.to_string());
    if let Err(ref err_msg) = result {
        state.telemetry.report_playback_error(
            Some(TelemetryPlaybackContext {
                item_id: Some(pb_item_id),
                item_name: Some(pb_item_name),
                play_method: None,
                video_codec: None,
                audio_codec: None,
                is_dolby_vision: false,
            }),
            TelemetryErrorContext {
                code: "MPV_LOAD_FAILED".to_string(),
                message: err_msg.clone(),
                domain: "libmpv".to_string(),
                http_status: None,
                is_fatal: false,
            },
            None,
        );
        if state.load_gen.load(Ordering::SeqCst) == my_gen {
            state
                .video_surface
                .set_layout(crate::video_surface::VideoLayoutMode::Hidden);
        }
    }
    result
}

#[tauri::command]
pub async fn mpv_play(state: State<'_, AppState>) -> Result<(), String> {
    state.player.play().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_pause(state: State<'_, AppState>) -> Result<(), String> {
    state.player.pause().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_toggle_play_pause(state: State<'_, AppState>) -> Result<(), String> {
    state
        .player
        .toggle_play_pause()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_stop(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.load_gen.fetch_add(1, Ordering::SeqCst);
    let pos_ms = state.player.get_snapshot().position_ms;
    state
        .playback_reporter
        .stop_and_report(Some(pos_ms))
        .await;
    state
        .video_surface
        .set_layout(crate::video_surface::VideoLayoutMode::Hidden);
    if state.floating_active.load(Ordering::SeqCst) {
        let _ = apply_floating_mini_player(&app, &state, false);
    }
    state.player.stop().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_seek_to(state: State<'_, AppState>, position_ms: u64) -> Result<(), String> {
    state
        .player
        .seek_to(position_ms)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_seek_by(state: State<'_, AppState>, delta_ms: i64) -> Result<(), String> {
    state
        .player
        .seek_by(delta_ms)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_select_audio_track(
    state: State<'_, AppState>,
    index: i64,
) -> Result<(), String> {
    state
        .player
        .select_audio_track(index)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_select_subtitle_track(
    state: State<'_, AppState>,
    index: Option<i64>,
) -> Result<(), String> {
    state
        .player
        .select_subtitle_track(index)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn mpv_set_volume(state: State<'_, AppState>, volume: f64) {
    state.player.set_volume(volume);
}

#[tauri::command]
pub fn mpv_set_muted(state: State<'_, AppState>, muted: bool) {
    state.player.set_muted(muted);
}

#[tauri::command]
pub fn mpv_set_playback_rate(state: State<'_, AppState>, rate: f64) {
    state.player.set_playback_rate(rate);
}

#[tauri::command]
pub async fn mpv_set_zoom_mode(
    state: State<'_, AppState>,
    mode: VideoZoomMode,
) -> Result<(), String> {
    state
        .player
        .set_zoom_mode(mode)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_skip_active_segment(state: State<'_, AppState>) -> Result<(), String> {
    state
        .player
        .skip_active_segment()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_suspend(state: State<'_, AppState>) -> Result<(), String> {
    state.player.suspend().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mpv_force_stop(
    app: AppHandle,
    state: State<'_, AppState>,
    reason: Option<String>,
) -> Result<(), String> {
    state.load_gen.fetch_add(1, Ordering::SeqCst);
    let pos_ms = state.player.get_snapshot().position_ms;
    state
        .playback_reporter
        .stop_and_report(Some(pos_ms))
        .await;
    state
        .video_surface
        .set_layout(crate::video_surface::VideoLayoutMode::Hidden);
    if state.floating_active.load(Ordering::SeqCst) {
        let _ = apply_floating_mini_player(&app, &state, false);
    }
    state
        .player
        .force_stop(reason)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn mpv_reset_concurrent_block(state: State<'_, AppState>) {
    state.player.reset_concurrent_block();
}

#[tauri::command]
pub async fn mpv_dispose(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.load_gen.fetch_add(1, Ordering::SeqCst);
    let pos_ms = state.player.get_snapshot().position_ms;
    state
        .playback_reporter
        .stop_and_report(Some(pos_ms))
        .await;
    state
        .video_surface
        .set_layout(crate::video_surface::VideoLayoutMode::Hidden);
    if state.floating_active.load(Ordering::SeqCst) {
        let _ = apply_floating_mini_player(&app, &state, false);
    }
    state.player.dispose().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::normalize_subtitle_delivery_url;

    #[test]
    fn normalizes_subrip_delivery_url_to_srt_preserving_query() {
        let input = "https://jellyxtv.duckdns.org/Videos/abc/def/Subtitles/0/0/Stream.subrip?ApiKey=tok123";
        let expected = "https://jellyxtv.duckdns.org/Videos/abc/def/Subtitles/0/0/Stream.srt?ApiKey=tok123";
        assert_eq!(normalize_subtitle_delivery_url(input), expected);

        let untouched = "https://jellyxtv.duckdns.org/Videos/abc/def/Subtitles/1/0/Stream.ass?ApiKey=tok123";
        assert_eq!(normalize_subtitle_delivery_url(untouched), untouched);
    }
}
