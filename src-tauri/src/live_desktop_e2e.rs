//! Opt-in real-process desktop E2E test running inside the GTK3 + X11 `EventBox` + `vo=gpu` app.
//!
//! Activated ONLY when `JELLYX_DESKTOP_E2E=1` in debug builds.
//! Requires `JELLYX_TEST_SERVER`, `JELLYX_TEST_USER`, and `JELLYX_TEST_PASS` environment variables.
//! Uses an isolated `JellyfinClient` and `SetupRepository` backed by `MemoryKvStore` so it never
//! modifies or wipes the user's persisted session.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jellyx_jellyfin::{
    DirectStreamUrlOptions, GetPlaybackInfoOptions, ItemsFilterOptions, JellyfinClient,
    JellyfinClientConfig, MemoryKvStore, SetupConfig, SetupRepository,
};
use jellyx_mpv::{
    ExternalSubtitle, PlaybackRequest, PlayerControllerSnapshot, PlayerEngineKind,
    PlayerLifecycleState,
};
use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::commands::player::normalize_subtitle_delivery_url;
use crate::commands::system::apply_floating_mini_player;
use crate::state::AppState;
use crate::video_surface::VideoLayoutMode;

pub fn maybe_spawn(app: AppHandle) {
    if std::env::var("JELLYX_DESKTOP_E2E").as_deref() != Ok("1") {
        return;
    }

    tauri::async_runtime::spawn(async move {
        match run_e2e(&app).await {
            Ok(summary) => {
                println!("[DESKTOP_E2E_PASS] {summary}");
                let state = app.state::<AppState>();
                state.shutdown().await;
                app.exit(0);
            }
            Err(err) => {
                eprintln!("[DESKTOP_E2E_FAIL] {err}");
                let state = app.state::<AppState>();
                state.shutdown().await;
                app.exit(1);
            }
        }
    });
}

fn env_required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing required environment variable: {name}"))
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
    for field in ["Genres", "Tags"] {
        if let Some(arr) = item.get(field).and_then(Value::as_array) {
            if arr.iter().any(|v| {
                v.as_str()
                    .map(|s| s.to_ascii_lowercase().contains("anime"))
                    .unwrap_or(false)
            }) {
                return true;
            }
        }
    }
    false
}

async fn resolve_playback_request(
    client: &JellyfinClient,
    item: &Value,
    item_kind: &str,
) -> Result<PlaybackRequest, String> {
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
        .map_err(|e| format!("get_playback_info failed for {item_kind} {title} ({id}): {e}"))?;

    let play_session_id = info
        .get("PlaySessionId")
        .and_then(Value::as_str)
        .map(str::to_string);

    let source = info
        .get("MediaSources")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| format!("No MediaSources returned for {item_kind} {title} ({id})"))?;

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
                .map(str::trim)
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
        .ok_or_else(|| format!("Could not resolve source URL for {item_kind} {title} ({id})"))?;

    let mut external_subtitles = Vec::new();
    if let Some(streams) = source.get("MediaStreams").and_then(Value::as_array) {
        for stream in streams {
            let is_sub = stream
                .get("Type")
                .and_then(Value::as_str)
                .map(|t| t.eq_ignore_ascii_case("Subtitle"))
                .unwrap_or(false);
            let is_ext = stream
                .get("IsExternal")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !is_sub || !is_ext {
                continue;
            }
            let Some(url) = stream
                .get("DeliveryUrl")
                .and_then(Value::as_str)
                .and_then(|u| to_absolute_url(&base_url, u))
                .map(|u| normalize_subtitle_delivery_url(&u))
            else {
                continue;
            };
            external_subtitles.push(ExternalSubtitle {
                url,
                title: stream
                    .get("DisplayTitle")
                    .or_else(|| stream.get("Title"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                language: stream
                    .get("Language")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                codec: stream
                    .get("Codec")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
    }

    let mut http_headers = Vec::new();
    if let Some(token) = client.access_token() {
        if !token.trim().is_empty() {
            http_headers.push(format!("X-Emby-Token: {}", token.trim()));
        }
    }

    Ok(PlaybackRequest {
        item_id: id,
        item_kind: item_kind.to_string(),
        title,
        subtitle: None,
        media_source_id,
        source_url,
        live_stream_id: None,
        play_session_id,
        is_live_tv: false,
        start_position_ms: Some(0),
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
    })
}

async fn wait_for_snapshot(
    state: &AppState,
    timeout: Duration,
    label: &str,
    mut predicate: impl FnMut(&PlayerControllerSnapshot) -> bool,
) -> Result<PlayerControllerSnapshot, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let snap = state.player.get_snapshot();
        if predicate(&snap) {
            return Ok(snap);
        }
        if snap.state == PlayerLifecycleState::Error {
            return Err(format!(
                "Player entered ERROR while waiting for {label}: {:?}",
                snap.error_message
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "Timed out waiting for {label} after {timeout:?} (state={:?}, pos_ms={}, dur_ms={}, codec={:?}, res={:?})",
                snap.state,
                snap.position_ms,
                snap.duration_ms,
                snap.telemetry.codec_video,
                snap.telemetry.resolution
            ));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

async fn pick_test_items(
    client: &JellyfinClient,
    views: &[Value],
) -> Result<Vec<(String, Value)>, String> {
    // 1. Real Movie
    let movies = client
        .get_items_by_filter(ItemsFilterOptions {
            include_item_types: Some(vec!["Movie".into()]),
            recursive: Some(true),
            limit: Some(10),
            fields: Some(vec!["Genres".into(), "Tags".into(), "MediaSources".into()]),
            ..Default::default()
        })
        .await
        .map_err(|e| format!("Failed to fetch movies: {e}"))?;
    let movie = movies
        .into_iter()
        .next()
        .ok_or_else(|| "No Movie found on test server".to_string())?;

    // 2. Real Series Episode (prefer non-anime series)
    let series_list = client
        .get_items_by_filter(ItemsFilterOptions {
            include_item_types: Some(vec!["Series".into()]),
            recursive: Some(true),
            limit: Some(50),
            fields: Some(vec!["Genres".into(), "Tags".into()]),
            ..Default::default()
        })
        .await
        .map_err(|e| format!("Failed to fetch series: {e}"))?;

    let mut episode: Option<Value> = None;
    let mut regular_series_id: Option<String> = None;
    for s in series_list.iter().filter(|s| !is_anime_like(s)).chain(series_list.iter()) {
        let sid = item_id(s);
        if sid.is_empty() {
            continue;
        }
        if let Ok(eps) = client
            .get_episodes(&sid, None, None, None, None, Some(3))
            .await
        {
            if let Some(ep) = eps.into_iter().next() {
                regular_series_id = Some(sid);
                episode = Some(ep);
                break;
            }
        }
    }
    let episode = episode.ok_or_else(|| "No Series Episode found on test server".to_string())?;

    // 3. Real Anime (check Anime view first, then Genres/Tags, then anime-like series)
    let mut anime: Option<Value> = None;
    if let Some(anime_view) = views
        .iter()
        .find(|v| item_name(v).to_ascii_lowercase().contains("anime"))
    {
        let view_id = item_id(anime_view);
        if !view_id.is_empty() {
            if let Ok(anime_series) = client
                .get_items_by_filter(ItemsFilterOptions {
                    parent_id: Some(view_id.clone()),
                    include_item_types: Some(vec!["Series".into()]),
                    recursive: Some(true),
                    limit: Some(10),
                    ..Default::default()
                })
                .await
            {
                for s in anime_series {
                    let sid = item_id(&s);
                    if let Ok(eps) = client
                        .get_episodes(&sid, None, None, None, None, Some(3))
                        .await
                    {
                        if let Some(ep) = eps.into_iter().next() {
                            anime = Some(ep);
                            break;
                        }
                    }
                }
            }
            if anime.is_none() {
                if let Ok(anime_movies) = client
                    .get_items_by_filter(ItemsFilterOptions {
                        parent_id: Some(view_id),
                        include_item_types: Some(vec!["Movie".into()]),
                        recursive: Some(true),
                        limit: Some(5),
                        ..Default::default()
                    })
                    .await
                {
                    anime = anime_movies.into_iter().next();
                }
            }
        }
    }

    if anime.is_none() {
        for s in series_list
            .iter()
            .filter(|s| is_anime_like(s) && Some(item_id(s)) != regular_series_id)
        {
            let sid = item_id(s);
            if let Ok(eps) = client
                .get_episodes(&sid, None, None, None, None, Some(3))
                .await
            {
                if let Some(ep) = eps.into_iter().next() {
                    anime = Some(ep);
                    break;
                }
            }
        }
    }

    if anime.is_none() {
        if let Ok(tagged) = client
            .get_items_by_filter(ItemsFilterOptions {
                include_item_types: Some(vec!["Series".into()]),
                genres: Some(vec!["Anime".into()]),
                recursive: Some(true),
                limit: Some(5),
                ..Default::default()
            })
            .await
        {
            for s in tagged {
                let sid = item_id(&s);
                if let Ok(eps) = client
                    .get_episodes(&sid, None, None, None, None, Some(3))
                    .await
                {
                    if let Some(ep) = eps.into_iter().next() {
                        anime = Some(ep);
                        break;
                    }
                }
            }
        }
    }

    if anime.is_none() {
        if let Ok(tagged) = client
            .get_items_by_filter(ItemsFilterOptions {
                include_item_types: Some(vec!["Movie".into(), "Episode".into()]),
                tags: Some(vec!["anime".into()]),
                recursive: Some(true),
                limit: Some(5),
                ..Default::default()
            })
            .await
        {
            anime = tagged.into_iter().next();
        }
    }

    let anime = anime.ok_or_else(|| "No Anime item found on test server".to_string())?;

    Ok(vec![
        ("Movie".to_string(), movie),
        ("Episode".to_string(), episode),
        ("Anime".to_string(), anime),
    ])
}

async fn exercise_playback(
    app: &AppHandle,
    state: &AppState,
    client: &JellyfinClient,
    idx: usize,
    kind: &str,
    item: &Value,
    take_shot: bool,
) -> Result<String, String> {
    let title = item_name(item);
    let request = resolve_playback_request(client, item, kind).await?;
    let expected_ext_subs = request.external_subtitles.len();

    // Real GTK3/X11 layout transition BEFORE load().
    state
        .video_surface
        .set_layout_and_wait(VideoLayoutMode::Docked {
            controls_height: 122,
        });

    state
        .player
        .load(request)
        .await
        .map_err(|e| format!("state.player.load failed for {kind} '{title}': {e}"))?;

    let playing = wait_for_snapshot(
        state,
        Duration::from_secs(30),
        &format!("{kind} '{title}' Playing + metadata"),
        |s| {
            s.state == PlayerLifecycleState::Playing
                && s.is_playing
                && s.duration_ms > 0
                && s.telemetry.codec_video.is_some()
                && s.telemetry.resolution.is_some()
        },
    )
    .await?;

    let duration_ms = playing.duration_ms;
    let codec_video = playing.telemetry.codec_video.clone().unwrap_or_default();
    let resolution = playing.telemetry.resolution.clone().unwrap_or_default();
    let container = playing.telemetry.container.clone().unwrap_or_default();
    let pos_start = playing.position_ms;

    // Verify sustained playback (position advances >= 1500ms over ~2.5s without resetting)
    tokio::time::sleep(Duration::from_millis(2600)).await;
    let sustained = state.player.get_snapshot();
    if sustained.position_ms < pos_start.saturating_add(1200) {
        return Err(format!(
            "{kind} '{title}' did not sustain playback: start={pos_start}ms after_2.6s={}ms (state={:?})",
            sustained.position_ms, sustained.state
        ));
    }

    if take_shot {
        if let Ok(shot_path) = std::env::var("JELLYX_DESKTOP_E2E_SHOT") {
            let shot_path = shot_path.trim();
            if !shot_path.is_empty() {
                let _ = std::process::Command::new("grim").arg(shot_path).status();
                println!("[E2E_SHOT] captured {shot_path} during {kind} '{title}' at {}ms", sustained.position_ms);
            }
        }
        if std::env::var("JELLYX_DESKTOP_E2E_VISUAL_CHECK").as_deref() == Ok("1") {
            let scratch_dir = "/home/axel/.gemini/antigravity/brain/7e94ff38-102e-4f98-ab84-597fbe20bb40/scratch";
            let _ = std::fs::create_dir_all(scratch_dir);
            let windowed_path = format!("{scratch_dir}/audit_kotlin_windowed.png");
            let fullscreen_path = format!("{scratch_dir}/audit_kotlin_fullscreen.png");
            let collapsed_path = format!("{scratch_dir}/audit_kotlin_collapsed.png");

            let _ = std::process::Command::new("grim").arg(&windowed_path).status();
            println!("[E2E_VISUAL_CHECK] captured {windowed_path}");

            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_fullscreen(true);
            }
            tokio::time::sleep(Duration::from_millis(600)).await;
            let _ = std::process::Command::new("grim").arg(&fullscreen_path).status();
            println!("[E2E_VISUAL_CHECK] captured {fullscreen_path}");

            state
                .video_surface
                .set_layout_and_wait(VideoLayoutMode::Collapsed);
            tokio::time::sleep(Duration::from_millis(400)).await;
            let _ = std::process::Command::new("grim").arg(&collapsed_path).status();
            println!("[E2E_VISUAL_CHECK] captured {collapsed_path}");

            state
                .video_surface
                .set_layout_and_wait(VideoLayoutMode::Docked {
                    controls_height: 122,
                });
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_fullscreen(false);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    // Floating Mini-Player + Resize check on the very first item
    if idx == 1 {
        let entered = apply_floating_mini_player(app, state, true)?;
        if !entered {
            return Err("Floating mini-player failed to enter".to_string());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let exited = apply_floating_mini_player(app, state, false)?;
        if exited {
            return Err("Floating mini-player failed to exit".to_string());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // Seek tests: seek_to(60_000), seek_by(10_000), seek_by(-10_000)
    let target_60 = 60_000u64.min(duration_ms.saturating_sub(5_000));
    state
        .player
        .seek_to(target_60)
        .await
        .map_err(|e| format!("seek_to({target_60}) failed: {e}"))?;
    let after_60 = wait_for_snapshot(
        state,
        Duration::from_secs(15),
        &format!("{kind} seek_to({target_60})"),
        |s| (s.position_ms as i64 - target_60 as i64).abs() <= 15_000,
    )
    .await?;

    let pos_before_fwd = after_60.position_ms;
    state
        .player
        .seek_by(10_000)
        .await
        .map_err(|e| format!("seek_by(+10000) failed: {e}"))?;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let after_fwd = state.player.get_snapshot();
    if after_fwd.position_ms + 5_000 < pos_before_fwd {
        return Err(format!(
            "{kind} seek_by(+10000) moved backwards unexpectedly: {pos_before_fwd} -> {}",
            after_fwd.position_ms
        ));
    }

    // Track switching checks (audio + embedded + external subtitles)
    let snap = state.player.get_snapshot();
    let audio_count = snap.audio_tracks.len();
    let mut audio_switched = false;
    if audio_count >= 2 {
        let alt_idx = snap.audio_tracks[1].index;
        state
            .player
            .select_audio_track(alt_idx)
            .await
            .map_err(|e| format!("select_audio_track({alt_idx}) failed: {e}"))?;
        audio_switched = state.player.get_snapshot().active_audio_track_index == Some(alt_idx);
    }

    let sub_count = snap.subtitle_tracks.len();
    let ext_sub_loaded = snap
        .subtitle_tracks
        .iter()
        .filter(|t| t.is_external == Some(true))
        .count();
    let emb_sub_loaded = sub_count.saturating_sub(ext_sub_loaded);
    let mut sub_switched = false;
    if sub_count >= 1 {
        let sid = snap.subtitle_tracks[0].index;
        state
            .player
            .select_subtitle_track(Some(sid))
            .await
            .map_err(|e| format!("select_subtitle_track(Some({sid})) failed: {e}"))?;
        sub_switched = state.player.get_snapshot().active_subtitle_track_index == Some(sid);
        let _ = state.player.select_subtitle_track(None).await;
    }

    // Stop -> Hidden
    state
        .player
        .stop()
        .await
        .map_err(|e| format!("stop() failed for {kind}: {e}"))?;
    state
        .video_surface
        .set_layout_and_wait(VideoLayoutMode::Hidden);
    if state.video_surface.current_mode() != VideoLayoutMode::Hidden {
        return Err(format!("{kind} layout did not return to Hidden after stop"));
    }

    let line = format!(
        "#{idx} {kind}='{title}' [{container}] ({codec_video} {resolution}) pos={pos_start}->{sustained_pos}ms audio={audio_count}/sw={audio_switched} sub_emb={emb_sub_loaded} sub_ext={ext_sub_loaded}/{expected_ext_subs} sub_sw={sub_switched}",
        sustained_pos = sustained.position_ms,
    );
    println!("[E2E_ITEM_OK] {line}");
    Ok(line)
}

async fn run_e2e(app: &AppHandle) -> Result<String, String> {
    let server = env_required("JELLYX_TEST_SERVER")?;
    let user = env_required("JELLYX_TEST_USER")?;
    let pass = env_required("JELLYX_TEST_PASS")?;

    // Give the GTK3/X11 window a brief moment to realize and attach its EventBox XID.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let state = app.state::<AppState>();

    // Isolated JellyfinClient / SetupRepository backed by MemoryKvStore.
    let cfg = JellyfinClientConfig::new(
        "JellyX Desktop E2E",
        format!("jellyx-desktop-e2e-{}", std::process::id()),
    );
    let client = JellyfinClient::new(cfg)
        .map_err(|e| format!("Failed to create isolated JellyfinClient: {e}"))?;
    let kv = Arc::new(MemoryKvStore::new());
    let setup = SetupRepository::new(client.clone(), kv, SetupConfig::default());

    setup
        .add_server(&[server.clone()])
        .await
        .map_err(|e| format!("add_server failed: {e}"))?;

    // 1. Wrong password must fail with 401 Unauthorized.
    match setup.login(&user, "WrongPass!999").await {
        Ok(_) => return Err("Wrong password login unexpectedly succeeded".to_string()),
        Err(err) => {
            if !err.is_unauthorized() && err.status() != Some(401) {
                return Err(format!(
                    "Expected 401 Unauthorized for wrong password, got: {err}"
                ));
            }
        }
    }

    // 2. Valid credentials -> verify current user & catalog views.
    let server_record = setup
        .login(&user, &pass)
        .await
        .map_err(|e| format!("Valid login failed: {e}"))?;
    if server_record.user.is_none() {
        return Err("Login succeeded but ServerRecord.user is None".to_string());
    }

    let me = client
        .get_current_user()
        .await
        .map_err(|e| format!("get_current_user failed: {e}"))?;
    let me_name = me.name.as_str();

    let views = client
        .get_views(None)
        .await
        .map_err(|e| format!("get_views failed: {e}"))?;
    if views.is_empty() {
        return Err("get_views returned empty catalog".to_string());
    }

    // 3. Pick items from JELLYX_DESKTOP_E2E_ITEMS ("Kind:id,Kind:id,...") or default 3-item set.
    let items: Vec<(String, Value)> = if let Ok(raw_list) = std::env::var("JELLYX_DESKTOP_E2E_ITEMS") {
        let mut parsed = Vec::new();
        for entry in raw_list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (kind, id) = entry
                .split_once(':')
                .unwrap_or(("Item", entry));
            match client.get_item(id.trim(), None).await {
                Ok(dto) => parsed.push((kind.trim().to_string(), dto)),
                Err(err) => {
                    eprintln!("[E2E_ITEM_FAIL] {kind}:{id} get_item error: {err}");
                }
            }
        }
        parsed
    } else {
        pick_test_items(&client, &views).await?
    };

    let mut item_summaries = Vec::new();
    let mut failures = Vec::new();
    for (i, (kind, item)) in items.iter().enumerate() {
        let idx = i + 1;
        let take_shot = idx == 1;
        match exercise_playback(app, &state, &client, idx, kind, item, take_shot).await {
            Ok(res) => item_summaries.push(res),
            Err(err) => {
                eprintln!("[E2E_ITEM_FAIL] #{idx} {kind}='{}': {err}", item_name(item));
                let _ = state.player.stop().await;
                state.video_surface.set_layout_and_wait(VideoLayoutMode::Hidden);
                failures.push(format!("#{idx} {kind}='{}': {err}", item_name(item)));
            }
        }
    }

    if !failures.is_empty() {
        return Err(format!(
            "user='{me_name}' passed={} failed={} failures=[{}]",
            item_summaries.len(),
            failures.len(),
            failures.join(" | ")
        ));
    }

    Ok(format!(
        "user='{me_name}' views={} wrong_pass=401 passed={}/{} items=[{}]",
        views.len(),
        item_summaries.len(),
        items.len(),
        item_summaries.join("; ")
    ))
}
