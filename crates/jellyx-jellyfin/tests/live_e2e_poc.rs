use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use jellyx_jellyfin::{
    build_desktop_mpv_device_profile, BaseItemDto, DirectStreamUrlOptions,
    GetPlaybackInfoOptions, ItemsFilterOptions, JellyfinClient, JellyfinClientConfig,
    JellyfinError, MemoryKvStore, SetupConfig, SetupRepository,
};
use serde_json::Value;

fn required_env(name: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| panic!("Missing required environment variable: {name}"))
}

fn item_id(item: &BaseItemDto) -> String {
    item.get("Id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn item_name(item: &BaseItemDto) -> String {
    item.get("Name")
        .and_then(Value::as_str)
        .unwrap_or("<unnamed>")
        .to_string()
}

fn item_type(item: &BaseItemDto) -> String {
    item.get("Type")
        .and_then(Value::as_str)
        .unwrap_or("<unknown>")
        .to_string()
}

async fn resolve_playable_episode(
    client: &JellyfinClient,
    series_id: &str,
) -> Option<(BaseItemDto, BaseItemDto)> {
    let seasons = client.get_seasons(series_id, None).await.ok()?;
    for season in seasons {
        let season_id = item_id(&season);
        if season_id.is_empty() {
            continue;
        }
        let episodes = client
            .get_episodes(series_id, Some(&season_id), None, None, None, Some(5))
            .await
            .ok()?;
        if let Some(ep) = episodes.into_iter().next() {
            if !item_id(&ep).is_empty() {
                return Some((season, ep));
            }
        }
    }

    // Fallback: query episodes directly without season_id
    let episodes = client
        .get_episodes(series_id, None, None, None, None, Some(5))
        .await
        .ok()?;
    episodes
        .into_iter()
        .find(|ep| !item_id(ep).is_empty())
        .map(|ep| (Value::Null, ep))
}

async fn inspect_playable_item(client: &JellyfinClient, label: &str, item: &BaseItemDto) {
    let id = item_id(item);
    let name = item_name(item);
    let kind = item_type(item);
    assert!(!id.is_empty(), "{label} item must have non-empty Id");

    println!("\n=== [{label}] Playback Inspection ===");
    println!("  Id:   {id}");
    println!("  Name: {name}");
    println!("  Type: {kind}");

    let profile = build_desktop_mpv_device_profile();
    let playback = client
        .get_playback_info(
            &id,
            GetPlaybackInfoOptions {
                device_profile: Some(profile),
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("get_playback_info failed for {label} ({id}): {e}"));

    let play_session_id = playback
        .get("PlaySessionId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let sources = playback
        .get("MediaSources")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{label} ({id}) PlaybackInfo missing MediaSources array"));
    assert!(
        !sources.is_empty(),
        "{label} ({id}) PlaybackInfo returned empty MediaSources"
    );

    let source = &sources[0];
    let source_id = source
        .get("Id")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_string();
    let container = source
        .get("Container")
        .and_then(Value::as_str)
        .map(str::to_string);
    let supports_direct_play = source
        .get("SupportsDirectPlay")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let supports_direct_stream = source
        .get("SupportsDirectStream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let supports_transcoding = source
        .get("SupportsTranscoding")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let streams = source
        .get("MediaStreams")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let audio_count = streams
        .iter()
        .filter(|s| s.get("Type").and_then(Value::as_str) == Some("Audio"))
        .count();
    let subtitle_count = streams
        .iter()
        .filter(|s| s.get("Type").and_then(Value::as_str) == Some("Subtitle"))
        .count();

    let detailed_item = client
        .get_item(&id, None)
        .await
        .unwrap_or_else(|e| panic!("get_item failed for {label} ({id}): {e}"));
    let chapters = detailed_item
        .get("Chapters")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|c| {
                    let cname = c
                        .get("Name")
                        .and_then(Value::as_str)
                        .unwrap_or("<unnamed>");
                    let ticks = c
                        .get("StartPositionTicks")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    format!("{cname}@{:.1}s", ticks as f64 / 10_000_000.0)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let direct_url = client
        .get_direct_stream_url(
            &id,
            &source_id,
            DirectStreamUrlOptions {
                container: container.clone(),
                play_session_id: play_session_id.clone(),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("get_direct_stream_url failed for {label} ({id}): {e}"));
    assert!(
        direct_url.contains("/Videos/") && direct_url.contains("Static=true"),
        "unexpected direct stream URL for {label}: {direct_url}"
    );

    let segments = client.get_media_segments(&id).await;

    println!("  MediaSourceId:        {source_id}");
    println!("  Container:            {}", container.as_deref().unwrap_or("<none>"));
    println!("  PlaySessionId:        {}", play_session_id.as_deref().unwrap_or("<none>"));
    println!("  SupportsDirectPlay:   {supports_direct_play}");
    println!("  SupportsDirectStream: {supports_direct_stream}");
    println!("  SupportsTranscoding:  {supports_transcoding}");
    println!("  Audio track count:    {audio_count}");
    println!("  Subtitle track count: {subtitle_count}");
    println!("  Chapters ({}): {:?}", chapters.len(), chapters);
    println!("  MediaSegments ({}): {:?}", segments.len(), segments);
    let redacted_url = direct_url
        .split("api_key=")
        .next()
        .unwrap_or(&direct_url);
    println!("  DirectStreamUrl:      {redacted_url}api_key=<redacted>");
}

#[tokio::test]
#[ignore]
async fn live_e2e_auth_catalog_and_playback_info() {
    let server_url = required_env("JELLYX_TEST_SERVER");
    let username = required_env("JELLYX_TEST_USER");
    let password = required_env("JELLYX_TEST_PASS");

    let cfg = JellyfinClientConfig::new("JellyX E2E Test", "jellyx-e2e-live-poc");
    let client = JellyfinClient::new(cfg).expect("failed to build JellyfinClient");
    let unauth_handler_called = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&unauth_handler_called);
        client.set_unauthorized_handler(Some(Arc::new(move |_| {
            flag.store(true, Ordering::SeqCst);
        })));
    }

    let store = Arc::new(MemoryKvStore::new());
    let setup = SetupRepository::new(client.clone(), store, SetupConfig::default());

    // 1. add_server + get_public_system_info
    let added = setup
        .add_server(std::slice::from_ref(&server_url))
        .await
        .expect("add_server failed");
    assert!(!added.server_id.is_empty(), "added server_id is empty");
    assert!(!added.is_offline_placeholder, "server should be online");

    let sys_info = client
        .get_public_system_info(None)
        .await
        .expect("get_public_system_info failed");
    assert_eq!(sys_info.id, added.server_id);
    println!(
        "Connected server: name='{}' id='{}' version='{}' active='{}'",
        sys_info.server_name,
        sys_info.id,
        sys_info.version.as_deref().unwrap_or("?"),
        added.active_address
    );

    // 2. Wrong password login -> HTTP 401, IPC payload status: 401, session state untouched
    let wrong_err = setup
        .login(&username, "WrongPassword!999")
        .await
        .expect_err("wrong password login unexpectedly succeeded");
    match &wrong_err {
        JellyfinError::Http { status, .. } => {
            assert_eq!(*status, 401, "expected HTTP 401, got {wrong_err:?}");
        }
        other => panic!("expected JellyfinError::Http {{ status: 401, .. }}, got {other:?}"),
    }
    let ipc_payload = wrong_err.to_ipc_payload();
    assert_eq!(ipc_payload["kind"], "Http");
    assert_eq!(ipc_payload["status"], 401);
    assert!(
        !unauth_handler_called.load(Ordering::SeqCst),
        "unauthorized handler should not fire for failed login attempts"
    );
    assert!(
        client.access_token().is_none(),
        "wrong password must not set access_token"
    );
    assert!(
        client.user_id().is_none(),
        "wrong password must not set user_id"
    );
    let srv_after_bad = setup.get_current_server().expect("current server missing");
    assert!(
        srv_after_bad.user.is_none(),
        "wrong password must not persist user credentials"
    );
    println!("Wrong-password test passed: status=401, ipc_payload={ipc_payload}");

    // 3. Valid login + get_current_user + post_capabilities
    let record = setup
        .login(&username, &password)
        .await
        .expect("valid login failed");
    assert_eq!(record.server_id, added.server_id);
    assert!(!record.is_offline_placeholder);
    let user = record.user.as_ref().expect("ServerRecord missing user");
    assert!(!user.access_token.is_empty(), "access_token is empty");
    assert!(!user.id.is_empty(), "user.id is empty");

    let current_user = client
        .get_current_user()
        .await
        .expect("get_current_user failed");
    assert_eq!(current_user.id, user.id);
    println!(
        "Authenticated user: name='{}' id='{}'",
        current_user.name, current_user.id
    );

    client
        .post_capabilities(None, None, None)
        .await
        .expect("post_capabilities failed");
    println!("post_capabilities succeeded");

    // 4. Catalog traversal
    let views = client.get_views(None).await.expect("get_views failed");
    assert!(!views.is_empty(), "expected at least one library view");
    println!("\nViews ({}):", views.len());
    for v in &views {
        println!(
            "  - {} (id={}, collectionType={})",
            item_name(v),
            item_id(v),
            v.get("CollectionType")
                .and_then(Value::as_str)
                .unwrap_or("<none>")
        );
    }

    let resume = client
        .get_resume_items(None, Some(10), None, None)
        .await
        .expect("get_resume_items failed");
    let next_up = client
        .get_next_up(None, None, Some(10), None, None)
        .await
        .expect("get_next_up failed");
    let latest = client
        .get_latest_media(None, None, Some(16), None)
        .await
        .expect("get_latest_media failed");
    let genres = client
        .get_genres(None, None)
        .await
        .expect("get_genres failed");
    let search = client
        .search_items("a", ItemsFilterOptions { limit: Some(10), ..Default::default() })
        .await
        .expect("search_items failed");
    let favorites = client
        .get_favorite_items(None, Some(20), None, None)
        .await
        .expect("get_favorite_items failed");

    println!("\nCatalog summary:");
    println!("  resume_items:   {}", resume.len());
    println!("  next_up:        {}", next_up.len());
    println!("  latest_media:   {}", latest.len());
    println!("  genres:         {}", genres.len());
    println!("  search('a'):    {}", search.len());
    println!("  favorite_items: {}", favorites.len());

    // 5a. Find 1 real Movie
    let movies = client
        .get_items_by_filter(ItemsFilterOptions {
            include_item_types: Some(vec!["Movie".into()]),
            recursive: Some(true),
            limit: Some(5),
            ..Default::default()
        })
        .await
        .expect("failed to query movies");
    let movie = movies
        .into_iter()
        .next()
        .expect("no Movie found on server");

    // 5b. Find 1 real Series Episode (via get_seasons + get_episodes)
    let series_list = client
        .get_items_by_filter(ItemsFilterOptions {
            include_item_types: Some(vec!["Series".into()]),
            recursive: Some(true),
            limit: Some(15),
            ..Default::default()
        })
        .await
        .expect("failed to query series");
    let mut found_episode: Option<(BaseItemDto, BaseItemDto, BaseItemDto)> = None;
    for s in series_list {
        let sid = item_id(&s);
        if sid.is_empty() {
            continue;
        }
        if let Some((season, ep)) = resolve_playable_episode(&client, &sid).await {
            found_episode = Some((s, season, ep));
            break;
        }
    }
    let (series, season, episode) = found_episode.expect("no Series Episode found on server");
    println!(
        "\nResolved Series Episode: series='{}' ({}) -> season='{}' ({}) -> episode='{}' ({})",
        item_name(&series),
        item_id(&series),
        item_name(&season),
        item_id(&season),
        item_name(&episode),
        item_id(&episode),
    );

    // 5c. Find 1 real Anime item (check Anime views first, then genre "Anime", then search "Anime")
    let mut anime_item: Option<BaseItemDto> = None;
    for v in &views {
        if item_name(v).to_lowercase().contains("anime") {
            let vid = item_id(v);
            println!("Found Anime view: '{}' ({})", item_name(v), vid);
            let candidates = client
                .get_items_by_filter(ItemsFilterOptions {
                    parent_id: Some(vid),
                    include_item_types: Some(vec!["Series".into(), "Movie".into(), "Episode".into()]),
                    recursive: Some(true),
                    limit: Some(10),
                    ..Default::default()
                })
                .await
                .unwrap_or_default();
            for cand in candidates {
                match item_type(&cand).as_str() {
                    "Movie" | "Episode" => {
                        anime_item = Some(cand);
                        break;
                    }
                    "Series" => {
                        if let Some((aseason, aep)) =
                            resolve_playable_episode(&client, &item_id(&cand)).await
                        {
                            println!(
                                "Resolved Anime Series Episode: series='{}' ({}) -> season='{}' ({}) -> episode='{}' ({})",
                                item_name(&cand),
                                item_id(&cand),
                                item_name(&aseason),
                                item_id(&aseason),
                                item_name(&aep),
                                item_id(&aep),
                            );
                            anime_item = Some(aep);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if anime_item.is_some() {
                break;
            }
        }
    }

    if anime_item.is_none() {
        let genre_matches: Vec<String> = genres
            .iter()
            .map(item_name)
            .filter(|g| g.to_lowercase().contains("anime"))
            .collect();
        if !genre_matches.is_empty() {
            println!("Trying Anime genre matches: {:?}", genre_matches);
            let candidates = client
                .get_items_by_filter(ItemsFilterOptions {
                    genres: Some(genre_matches),
                    include_item_types: Some(vec!["Series".into(), "Movie".into(), "Episode".into()]),
                    recursive: Some(true),
                    limit: Some(10),
                    ..Default::default()
                })
                .await
                .unwrap_or_default();
            for cand in candidates {
                match item_type(&cand).as_str() {
                    "Movie" | "Episode" => {
                        anime_item = Some(cand);
                        break;
                    }
                    "Series" => {
                        if let Some((_, aep)) =
                            resolve_playable_episode(&client, &item_id(&cand)).await
                        {
                            anime_item = Some(aep);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if anime_item.is_none() {
        let candidates = client
            .search_items(
                "Anime",
                ItemsFilterOptions {
                    include_item_types: Some(vec!["Series".into(), "Movie".into(), "Episode".into()]),
                    limit: Some(10),
                    ..Default::default()
                },
            )
            .await
            .unwrap_or_default();
        for cand in candidates {
            match item_type(&cand).as_str() {
                "Movie" | "Episode" => {
                    anime_item = Some(cand);
                    break;
                }
                "Series" => {
                    if let Some((_, aep)) =
                        resolve_playable_episode(&client, &item_id(&cand)).await
                    {
                        anime_item = Some(aep);
                        break;
                    }
                }
                _ => {}
            }
        }
    }

    let anime = anime_item.expect("no Anime item found on server");

    // 6. Verify playback info, direct stream URL, and media segments for all 3
    inspect_playable_item(&client, "MOVIE", &movie).await;
    inspect_playable_item(&client, "SERIES_EPISODE", &episode).await;
    inspect_playable_item(&client, "ANIME", &anime).await;

    println!("\nALL LIVE E2E POC CHECKS PASSED!");
}
