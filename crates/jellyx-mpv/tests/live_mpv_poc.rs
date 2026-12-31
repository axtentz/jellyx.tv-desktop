//! Live headless `libmpv` end-to-end integration test against a real Jellyfin server.
//!
//! Run with:
//! ```bash
//! JELLYX_TEST_SERVER="https://..." \
//! JELLYX_TEST_USER="..." \
//! JELLYX_TEST_PASS="..." \
//! cargo test -p jellyx-mpv --test live_mpv_poc -- --ignored --nocapture
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use jellyx_jellyfin::{
    DirectStreamUrlOptions, GetPlaybackInfoOptions, ItemsFilterOptions, JellyfinClient,
    JellyfinClientConfig,
};
use jellyx_mpv::{
    ActiveSubtitleRenderMode, ExternalSubtitle, MpvPlayerController, PlaybackRequest,
    PlayerControllerSnapshot, PlayerEngineKind, PlayerLifecycleState, RealMpvBackend,
    VideoZoomMode,
};
use serde_json::Value;

fn env_required(name: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| panic!("Missing required environment variable: {name}"))
}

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

fn item_id(item: &Value) -> String {
    item.get("Id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn item_name(item: &Value) -> String {
    item.get("Name")
        .and_then(Value::as_str)
        .unwrap_or("(unnamed)")
        .to_string()
}

fn is_anime_like(item: &Value) -> bool {
    let name = item_name(item).to_ascii_lowercase();
    if name.contains("anime") {
        return true;
    }
    if let Some(genres) = item.get("Genres").and_then(Value::as_array) {
        if genres.iter().any(|g| {
            g.as_str()
                .map(|s| s.to_ascii_lowercase().contains("anime"))
                .unwrap_or(false)
        }) {
            return true;
        }
    }
    if let Some(tags) = item.get("Tags").and_then(Value::as_array) {
        if tags.iter().any(|t| {
            t.as_str()
                .map(|s| s.to_ascii_lowercase().contains("anime"))
                .unwrap_or(false)
        }) {
            return true;
        }
    }
    false
}

async fn resolve_playback_request(
    client: &JellyfinClient,
    item: &Value,
    item_kind: &str,
) -> PlaybackRequest {
    let id = item_id(item);
    let title = item_name(item);
    let base_url = client.base_url();

    let info = client
        .get_playback_info(
            &id,
            GetPlaybackInfoOptions {
                enable_direct_play: Some(true),
                enable_direct_stream: Some(true),
                enable_transcoding: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("get_playback_info failed for {item_kind} {title} ({id}): {e}"));

    let play_session_id = info
        .get("PlaySessionId")
        .and_then(Value::as_str)
        .map(str::to_string);

    let source = info
        .get("MediaSources")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .unwrap_or_else(|| panic!("No MediaSources returned for {item_kind} {title} ({id})"));

    let media_source_id = source
        .get("Id")
        .and_then(Value::as_str)
        .map(str::to_string);

    let duration_ms = source
        .get("RunTimeTicks")
        .and_then(Value::as_i64)
        .filter(|&t| t > 0)
        .map(|t| (t / 10_000) as u64);

    let source_url = source
        .get("DirectStreamUrl")
        .and_then(Value::as_str)
        .and_then(|u| to_absolute_url(&base_url, u))
        .or_else(|| {
            let ms_id = media_source_id.as_deref()?;
            let container = source
                .get("Container")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty() && !c.contains(','))
                .map(str::to_string);
            client
                .get_direct_stream_url(
                    &id,
                    ms_id,
                    DirectStreamUrlOptions {
                        container,
                        play_session_id: play_session_id.clone(),
                        live_stream_id: None,
                        tag: source.get("ETag").and_then(Value::as_str).map(str::to_string),
                    },
                )
                .ok()
        })
        .or_else(|| {
            source
                .get("TranscodingUrl")
                .and_then(Value::as_str)
                .and_then(|u| to_absolute_url(&base_url, u))
        })
        .unwrap_or_else(|| panic!("Could not resolve URL for {item_kind} {title} ({id})"));

    let mut external_subtitles = Vec::new();
    if let Some(streams) = source.get("MediaStreams").and_then(Value::as_array) {
        for s in streams {
            let is_sub = s
                .get("Type")
                .and_then(Value::as_str)
                .map(|t| t.eq_ignore_ascii_case("Subtitle"))
                .unwrap_or(false);
            let is_ext = s
                .get("IsExternal")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !is_sub || !is_ext {
                continue;
            }
            if let Some(url) = s
                .get("DeliveryUrl")
                .and_then(Value::as_str)
                .and_then(|u| to_absolute_url(&base_url, u))
            {
                external_subtitles.push(ExternalSubtitle {
                    url,
                    title: s
                        .get("DisplayTitle")
                        .or_else(|| s.get("Title"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    language: s.get("Language").and_then(Value::as_str).map(str::to_string),
                    codec: s.get("Codec").and_then(Value::as_str).map(str::to_string),
                });
            }
        }
    }

    let mut http_headers = Vec::new();
    if let Some(tok) = client.access_token() {
        http_headers.push(format!("X-Emby-Token: {tok}"));
    }

    PlaybackRequest {
        item_id: id,
        item_kind: item_kind.to_string(),
        title,
        subtitle: None,
        media_source_id,
        source_url,
        live_stream_id: None,
        play_session_id,
        is_live_tv: false,
        start_position_ms: None,
        duration_ms,
        audio_track_index: None,
        subtitle_track_index: None,
        preferred_audio_language: None,
        preferred_subtitle_language: None,
        preferred_engine: Some(PlayerEngineKind::LibmpvDesktop),
        subtitle_mode: None,
        series_id: None,
        season_id: None,
        next_episode_id: None,
        next_episode_title: None,
        backdrop_url: None,
        chapters: Vec::new(),
        segments: Vec::new(),
        external_subtitles,
        http_headers,
    }
}

async fn wait_for(
    controller: &MpvPlayerController,
    timeout: Duration,
    label: &str,
    predicate: impl Fn(&PlayerControllerSnapshot) -> bool,
) -> PlayerControllerSnapshot {
    let start = Instant::now();
    loop {
        let snap = controller.get_snapshot();
        if predicate(&snap) {
            return snap;
        }
        if snap.state == PlayerLifecycleState::Error {
            panic!(
                "Player entered ERROR while waiting for {label}: {:?}",
                snap.error_message
            );
        }
        if start.elapsed() >= timeout {
            panic!(
                "Timed out after {:?} waiting for {label}. Last snapshot: state={:?}, pos={}ms, dur={}ms, codec_v={:?}, res={:?}, fps={:?}, audio={}, subs={}",
                timeout,
                snap.state,
                snap.position_ms,
                snap.duration_ms,
                snap.telemetry.codec_video,
                snap.telemetry.resolution,
                snap.telemetry.fps,
                snap.audio_tracks.len(),
                snap.subtitle_tracks.len(),
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn pick_first_episode(client: &JellyfinClient, series_id: &str) -> Option<Value> {
    let eps = client
        .get_episodes(
            series_id,
            None,
            None,
            Some(&["MediaSources".to_string(), "Genres".to_string()]),
            None,
            Some(5),
        )
        .await
        .ok()?;
    eps.into_iter().next()
}

async fn resolve_three_media_items(
    client: &JellyfinClient,
) -> (
    (&'static str, Value, &'static str),
    (&'static str, Value, &'static str),
    (&'static str, Value, &'static str),
) {
    let views = client.get_views(None).await.expect("get_views failed");
    println!("Available libraries ({}):", views.len());
    for v in &views {
        println!(
            "  - {} (id={}, collectionType={:?})",
            item_name(v),
            item_id(v),
            v.get("CollectionType").and_then(Value::as_str)
        );
    }

    let anime_view = views
        .iter()
        .find(|v| item_name(v).to_ascii_lowercase().contains("anime"));

    // 1. Movie
    let movies = client
        .get_items_by_filter(ItemsFilterOptions {
            include_item_types: Some(vec!["Movie".to_string()]),
            recursive: Some(true),
            limit: Some(10),
            fields: Some(vec!["Genres".to_string(), "Tags".to_string()]),
            ..Default::default()
        })
        .await
        .expect("movie query failed");
    let movie = movies
        .iter()
        .find(|m| !is_anime_like(m))
        .cloned()
        .or_else(|| movies.into_iter().next())
        .expect("Expected at least 1 Movie on the server");

    // 2. Series Episode (non-anime)
    let series_list = client
        .get_items_by_filter(ItemsFilterOptions {
            include_item_types: Some(vec!["Series".to_string()]),
            recursive: Some(true),
            limit: Some(25),
            fields: Some(vec!["Genres".to_string(), "Tags".to_string()]),
            ..Default::default()
        })
        .await
        .expect("series query failed");

    let mut episode = None;
    for s in series_list.iter().filter(|s| !is_anime_like(s)) {
        if let Some(anime_v) = anime_view {
            if s.get("ParentId").and_then(Value::as_str) == Some(item_id(anime_v).as_str()) {
                continue;
            }
        }
        if let Some(ep) = pick_first_episode(client, &item_id(s)).await {
            episode = Some(ep);
            break;
        }
    }
    if episode.is_none() {
        for s in &series_list {
            if let Some(ep) = pick_first_episode(client, &item_id(s)).await {
                episode = Some(ep);
                break;
            }
        }
    }
    let episode = episode.expect("Expected at least 1 Series Episode on the server");

    // 3. Anime
    let mut anime_item: Option<(Value, &'static str)> = None;
    if let Some(av) = anime_view {
        let av_id = item_id(av);
        if let Ok(res) = client
            .get_items_by_filter(ItemsFilterOptions {
                parent_id: Some(av_id.clone()),
                include_item_types: Some(vec!["Series".to_string(), "Movie".to_string()]),
                recursive: Some(true),
                limit: Some(10),
                fields: Some(vec!["Genres".to_string(), "Tags".to_string()]),
                ..Default::default()
            })
            .await
        {
            for candidate in res {
                let kind = candidate.get("Type").and_then(Value::as_str).unwrap_or("");
                if kind.eq_ignore_ascii_case("Series") {
                    if let Some(ep) = pick_first_episode(client, &item_id(&candidate)).await {
                        anime_item = Some((ep, "Episode"));
                        break;
                    }
                } else if kind.eq_ignore_ascii_case("Movie") {
                    anime_item = Some((candidate, "Movie"));
                    break;
                }
            }
        }
    }

    if anime_item.is_none() {
        if let Ok(res) = client
            .get_items_by_filter(ItemsFilterOptions {
                include_item_types: Some(vec!["Series".to_string(), "Movie".to_string()]),
                genres: Some(vec!["Anime".to_string()]),
                recursive: Some(true),
                limit: Some(10),
                fields: Some(vec!["Genres".to_string(), "Tags".to_string()]),
                ..Default::default()
            })
            .await
        {
            for candidate in res {
                let kind = candidate.get("Type").and_then(Value::as_str).unwrap_or("");
                if kind.eq_ignore_ascii_case("Series") {
                    if let Some(ep) = pick_first_episode(client, &item_id(&candidate)).await {
                        anime_item = Some((ep, "Episode"));
                        break;
                    }
                } else if kind.eq_ignore_ascii_case("Movie") {
                    anime_item = Some((candidate, "Movie"));
                    break;
                }
            }
        }
    }

    let (anime, anime_kind) = anime_item.unwrap_or_else(|| {
        let fallback = series_list
            .iter()
            .find(|s| is_anime_like(s))
            .expect("Expected at least 1 Anime item on the server");
        panic!(
            "Found anime series {} ({}) but could not fetch episode",
            item_name(fallback),
            item_id(fallback)
        );
    });

    (
        ("Movie", movie, "Movie"),
        ("Series Episode", episode, "Episode"),
        ("Anime", anime, anime_kind),
    )
}

async fn exercise_playback(
    controller: &MpvPlayerController,
    client: &JellyfinClient,
    label: &str,
    item: &Value,
    item_kind: &str,
) {
    println!("\n=== [{label}] {} (id={}) ===", item_name(item), item_id(item));
    let req = resolve_playback_request(client, item, item_kind).await;
    println!(
        "  Resolved URL: <{} scheme, mediaSourceId={:?}, playSessionId={:?}, extSubs={}>",
        if req.source_url.starts_with("https://") {
            "https"
        } else {
            "http"
        },
        req.media_source_id,
        req.play_session_id,
        req.external_subtitles.len()
    );

    controller
        .load(req)
        .await
        .unwrap_or_else(|e| panic!("[{label}] controller.load failed: {e}"));

    let snap = wait_for(
        controller,
        Duration::from_secs(30),
        &format!("{label} Playing + telemetry"),
        |s| {
            s.state == PlayerLifecycleState::Playing
                && s.is_playing
                && s.duration_ms > 0
                && s.telemetry.codec_video.is_some()
                && s.telemetry.resolution.is_some()
                && s.telemetry.fps.is_some()
                && !s.audio_tracks.is_empty()
        },
    )
    .await;

    println!(
        "  Playing: duration={}ms, codec_video={:?}, codec_audio={:?}, res={:?}, fps={:?}, container={:?}, channels={:?}",
        snap.duration_ms,
        snap.telemetry.codec_video,
        snap.telemetry.codec_audio,
        snap.telemetry.resolution,
        snap.telemetry.fps,
        snap.telemetry.container,
        snap.telemetry.audio_channels
    );
    println!(
        "  Audio tracks ({}): {:?}",
        snap.audio_tracks.len(),
        snap.audio_tracks
            .iter()
            .map(|t| format!("aid={} '{}' ({:?}/{:?})", t.index, t.label, t.language, t.codec))
            .collect::<Vec<_>>()
    );
    println!(
        "  Subtitle tracks ({}): {:?}",
        snap.subtitle_tracks.len(),
        snap.subtitle_tracks
            .iter()
            .map(|t| format!("sid={} '{}' ({:?}/{:?}, ext={:?})", t.index, t.label, t.language, t.codec, t.is_external))
            .collect::<Vec<_>>()
    );

    assert_eq!(snap.state, PlayerLifecycleState::Playing);
    assert!(snap.duration_ms > 0);
    assert!(snap.telemetry.codec_video.is_some());
    assert!(snap.telemetry.resolution.is_some());
    assert!(snap.telemetry.fps.is_some());

    // Seek tests
    let target_seek = 60_000.min(snap.duration_ms.saturating_div(3)).max(5_000);
    let pos_before = snap.position_ms;
    controller
        .seek_to(target_seek)
        .await
        .expect("seek_to failed");
    let after_seek = wait_for(
        controller,
        Duration::from_secs(10),
        &format!("{label} seek_to({target_seek})"),
        |s| s.position_ms >= target_seek.saturating_sub(5_000),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after_seek_settled = controller.get_snapshot().position_ms;
    println!(
        "  Seek: before={}ms -> seek_to({}) -> {}ms (settled={}ms)",
        pos_before, target_seek, after_seek.position_ms, after_seek_settled
    );
    assert!(
        after_seek_settled >= target_seek.saturating_sub(8_000),
        "Expected position near {target_seek}ms, got {after_seek_settled}ms"
    );

    let before_fwd = after_seek_settled;
    controller.seek_by(15_000).await.expect("seek_by(+15s) failed");
    tokio::time::sleep(Duration::from_millis(700)).await;
    let after_fwd = controller.get_snapshot().position_ms;
    println!("  SeekBy(+15000ms): {}ms -> {}ms", before_fwd, after_fwd);
    assert!(
        after_fwd > before_fwd.saturating_add(3_000),
        "Expected seek_by(+15s) to advance position: {before_fwd} -> {after_fwd}"
    );

    controller
        .seek_by(-10_000)
        .await
        .expect("seek_by(-10s) failed");
    tokio::time::sleep(Duration::from_millis(700)).await;
    let after_back = controller.get_snapshot().position_ms;
    println!("  SeekBy(-10000ms): {}ms -> {}ms", after_fwd, after_back);
    assert!(
        after_back < after_fwd,
        "Expected seek_by(-10s) to rewind position: {after_fwd} -> {after_back}"
    );

    // Audio track switching
    if snap.audio_tracks.len() >= 2 {
        let target_aid = snap.audio_tracks[1].index;
        controller
            .select_audio_track(target_aid)
            .await
            .expect("select_audio_track failed");
        let after_audio = controller.get_snapshot();
        assert_eq!(after_audio.active_audio_track_index, Some(target_aid));
        println!(
            "  Audio switched to aid={} ('{}')",
            target_aid, snap.audio_tracks[1].label
        );
    } else {
        println!("  Audio switch skipped (only {} track(s))", snap.audio_tracks.len());
    }

    // Subtitle track switching
    if let Some(first_sub) = snap.subtitle_tracks.first() {
        let target_sid = first_sub.index;
        controller
            .select_subtitle_track(Some(target_sid))
            .await
            .expect("select_subtitle_track(Some) failed");
        let s_on = controller.get_snapshot();
        assert_eq!(s_on.active_subtitle_track_index, Some(target_sid));
        assert_eq!(
            s_on.telemetry.subtitle_render_mode,
            ActiveSubtitleRenderMode::NativeText
        );

        controller
            .select_subtitle_track(None)
            .await
            .expect("select_subtitle_track(None) failed");
        let s_off = controller.get_snapshot();
        assert_eq!(s_off.active_subtitle_track_index, None);
        assert_eq!(
            s_off.telemetry.subtitle_render_mode,
            ActiveSubtitleRenderMode::Off
        );
        println!(
            "  Subtitle switched: sid={} ('{}') -> None (sid=no)",
            target_sid, first_sub.label
        );
    } else {
        println!("  Subtitle switch skipped (0 tracks)");
    }

    // Pause / Play
    controller.pause().await.expect("pause failed");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let paused = controller.get_snapshot();
    assert_eq!(paused.state, PlayerLifecycleState::Paused);
    assert!(!paused.is_playing);

    controller.play().await.expect("play failed");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let resumed = controller.get_snapshot();
    assert_eq!(resumed.state, PlayerLifecycleState::Playing);
    assert!(resumed.is_playing);

    // Rate / Zoom / Volume / Mute
    controller.set_playback_rate(1.25);
    assert!((controller.get_snapshot().playback_rate - 1.25).abs() < 1e-3);

    controller
        .set_zoom_mode(VideoZoomMode::Zoom219)
        .await
        .expect("set_zoom_mode failed");
    assert_eq!(controller.get_zoom_mode(), VideoZoomMode::Zoom219);

    controller.set_volume(0.6);
    assert!((controller.get_snapshot().volume - 0.6).abs() < 1e-3);

    controller.set_muted(true);
    assert!(controller.get_snapshot().is_muted);

    // Reset controls before stopping
    controller.set_playback_rate(1.0);
    controller.set_muted(false);
    let _ = controller.set_zoom_mode(VideoZoomMode::Contain).await;

    // Clean stop
    controller.stop().await.expect("stop failed");
    let stopped = controller.get_snapshot();
    assert_eq!(stopped.state, PlayerLifecycleState::Idle);
    assert!(!stopped.is_playing);
    assert_eq!(stopped.position_ms, 0);
    assert_eq!(stopped.duration_ms, 0);
    assert!(stopped.audio_tracks.is_empty());
    assert!(stopped.subtitle_tracks.is_empty());
    println!("  Controls (pause/play/rate=1.25/zoom219/vol=0.6/mute/stop): OK");
}

#[tokio::test]
#[ignore = "Live E2E test requiring JELLYX_TEST_SERVER, JELLYX_TEST_USER, and JELLYX_TEST_PASS"]
async fn live_headless_mpv_playback_poc() {
    let server = env_required("JELLYX_TEST_SERVER");
    let user = env_required("JELLYX_TEST_USER");
    let pass = env_required("JELLYX_TEST_PASS");

    let mut cfg = JellyfinClientConfig::new("JellyX Live POC", "jellyx-live-mpv-poc");
    cfg.base_url = Some(server);
    let client = JellyfinClient::new(cfg).expect("Failed to create JellyfinClient");
    let auth = client
        .authenticate_by_name(&user, &pass)
        .await
        .expect("Authentication against JELLYX_TEST_SERVER failed");
    println!("Authenticated as user '{}' (id={})", auth.user.name, auth.user.id);

    let (movie_entry, episode_entry, anime_entry) = resolve_three_media_items(&client).await;

    let backend = Arc::new(RealMpvBackend::new_headless());
    let controller = MpvPlayerController::new(backend);

    exercise_playback(
        &controller,
        &client,
        movie_entry.0,
        &movie_entry.1,
        movie_entry.2,
    )
    .await;
    exercise_playback(
        &controller,
        &client,
        episode_entry.0,
        &episode_entry.1,
        episode_entry.2,
    )
    .await;
    exercise_playback(
        &controller,
        &client,
        anime_entry.0,
        &anime_entry.1,
        anime_entry.2,
    )
    .await;

    controller.dispose().await;
    println!("\nALL 3 LIVE HEADLESS LIBMPV PLAYBACK CHECKS PASSED.");
}
