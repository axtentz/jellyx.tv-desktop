//! `jellyx-mpv`: Dynamic `libmpv` playback engine and controller for JellyX.TV Desktop.

pub mod controller;
pub mod engine;
pub mod ffi;
pub mod types;

pub use controller::{
    match_preferred_audio_track, match_preferred_subtitle_track, resolve_active_segment,
    MpvPlayerController, LIVE_RECONNECT_BACKOFF_MS,
};
pub use engine::{
    parse_mpv_track_list, parse_mpv_track_telemetry, parse_mpv_video_params, zoom_mode_properties,
    MockMpvBackend, MockMpvState, MpvBackend, MpvBackendEvent, MpvPropertyValue, RealMpvBackend,
    ZoomProperties, OBSERVED_PROPERTIES,
};
pub use ffi::{
    default_library_candidates, is_libmpv_available, MpvError, MpvEvent, MpvEventEndFile,
    MpvEventLogMessage, MpvEventProperty, MpvEventStartFile, MpvHandle, MpvLibrary,
    MPV_CLIENT_API_VERSION, MPV_END_FILE_REASON_EOF, MPV_END_FILE_REASON_ERROR,
    MPV_END_FILE_REASON_QUIT, MPV_END_FILE_REASON_REDIRECT, MPV_END_FILE_REASON_STOP,
    MPV_EVENT_AUDIO_RECONFIG, MPV_EVENT_CLIENT_MESSAGE, MPV_EVENT_COMMAND_REPLY,
    MPV_EVENT_END_FILE, MPV_EVENT_FILE_LOADED, MPV_EVENT_GET_PROPERTY_REPLY, MPV_EVENT_HOOK,
    MPV_EVENT_IDLE, MPV_EVENT_LOG_MESSAGE, MPV_EVENT_NONE, MPV_EVENT_PLAYBACK_RESTART,
    MPV_EVENT_PROPERTY_CHANGE, MPV_EVENT_QUEUE_OVERFLOW, MPV_EVENT_SEEK,
    MPV_EVENT_SET_PROPERTY_REPLY, MPV_EVENT_SHUTDOWN, MPV_EVENT_START_FILE, MPV_EVENT_TICK,
    MPV_EVENT_VIDEO_RECONFIG, MPV_FORMAT_BYTE_ARRAY, MPV_FORMAT_DOUBLE, MPV_FORMAT_FLAG,
    MPV_FORMAT_INT64, MPV_FORMAT_NODE, MPV_FORMAT_NODE_ARRAY, MPV_FORMAT_NODE_MAP,
    MPV_FORMAT_NONE, MPV_FORMAT_OSD_STRING, MPV_FORMAT_STRING,
};
pub use types::{
    ActiveSubtitleRenderMode, ExternalSubtitle, LiveChannelEpg, PlaybackChapterMarker,
    PlaybackRequest, PlaybackSegmentMarker, PlaybackSegmentType, PlaybackTrack, PlaybackTrackType,
    PlayerControllerSnapshot, PlayerEngineKind, PlayerLifecycleState, PlayerSubtitleCue,
    PlayerTelemetry, RamTier, SubtitleRenderPreference, VideoZoomMode,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    fn sample_vod_request() -> PlaybackRequest {
        PlaybackRequest {
            item_id: "movie-1".to_string(),
            item_kind: "Movie".to_string(),
            title: "Sample Film".to_string(),
            subtitle: Some("2025".to_string()),
            media_source_id: Some("ms-1".to_string()),
            source_url: "http://127.0.0.1:8096/Videos/movie-1/stream".to_string(),
            live_stream_id: None,
            play_session_id: Some("sess-1".to_string()),
            is_live_tv: false,
            start_position_ms: Some(15_000),
            duration_ms: Some(120_000),
            audio_track_index: Some(1),
            subtitle_track_index: Some(2),
            preferred_audio_language: None,
            preferred_subtitle_language: None,
            preferred_engine: Some(PlayerEngineKind::LibmpvDesktop),
            subtitle_mode: Some(SubtitleRenderPreference::Auto),
            series_id: None,
            season_id: None,
            next_episode_id: None,
            next_episode_title: None,
            backdrop_url: None,
            chapters: vec![PlaybackChapterMarker {
                start_position_ms: 0,
                name: Some("Start".to_string()),
            }],
            segments: vec![
                PlaybackSegmentMarker {
                    segment_type: PlaybackSegmentType::Intro,
                    start_ms: 10_000,
                    end_ms: 45_000,
                },
                PlaybackSegmentMarker {
                    segment_type: PlaybackSegmentType::Outro,
                    start_ms: 100_000,
                    end_ms: 120_000,
                },
            ],
            external_subtitles: Vec::new(),
            http_headers: Vec::new(),
        }
    }

    fn sample_live_request() -> PlaybackRequest {
        PlaybackRequest {
            item_id: "ch-42".to_string(),
            item_kind: "TvChannel".to_string(),
            title: "Live News HD".to_string(),
            subtitle: None,
            media_source_id: None,
            source_url: "http://127.0.0.1:8096/LiveTv/ch-42.ts".to_string(),
            live_stream_id: Some("live-42".to_string()),
            play_session_id: Some("sess-live".to_string()),
            is_live_tv: true,
            start_position_ms: None,
            duration_ms: None,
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
            external_subtitles: Vec::new(),
            http_headers: Vec::new(),
        }
    }

    #[test]
    fn real_libmpv_is_available_and_matches_abi_version() {
        assert!(
            is_libmpv_available(),
            "expected libmpv.so.2 to be loadable on this Linux machine"
        );
        let lib = MpvLibrary::load().expect("MpvLibrary::load should succeed");
        let ver = lib.client_api_version().expect("api version symbol");
        let major = ver >> 16;
        let minor = ver & 0xffff;
        assert_eq!(major, 2, "expected libmpv major ABI 2, got {major}.{minor}");

        // Verify C struct layouts and field offsets match libmpv 2.5.0 on 64-bit Linux.
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<MpvEvent>(), 24);
            assert_eq!(std::mem::offset_of!(MpvEvent, event_id), 0);
            assert_eq!(std::mem::offset_of!(MpvEvent, error), 4);
            assert_eq!(std::mem::offset_of!(MpvEvent, reply_userdata), 8);
            assert_eq!(std::mem::offset_of!(MpvEvent, data), 16);

            assert_eq!(std::mem::size_of::<MpvEventProperty>(), 24);
            assert_eq!(std::mem::offset_of!(MpvEventProperty, name), 0);
            assert_eq!(std::mem::offset_of!(MpvEventProperty, format), 8);
            assert_eq!(std::mem::offset_of!(MpvEventProperty, data), 16);

            assert_eq!(std::mem::size_of::<MpvEventEndFile>(), 32);
            assert_eq!(std::mem::offset_of!(MpvEventEndFile, reason), 0);
            assert_eq!(std::mem::offset_of!(MpvEventEndFile, error), 4);
            assert_eq!(std::mem::offset_of!(MpvEventEndFile, playlist_entry_id), 8);
            assert_eq!(std::mem::offset_of!(MpvEventEndFile, playlist_insert_id), 16);
            assert_eq!(std::mem::offset_of!(MpvEventEndFile, playlist_insert_num_entries), 24);

            assert_eq!(std::mem::size_of::<MpvEventStartFile>(), 8);
        }
    }

    #[test]
    fn mpv_create_succeeds_after_non_c_locale_like_gtk() {
        #[cfg(unix)]
        unsafe {
            // Simulate gtk_init() switching LC_NUMERIC to a non-C locale.
            let res = libc::setlocale(
                libc::LC_NUMERIC,
                b"en_US.UTF-8\0".as_ptr() as *const std::os::raw::c_char,
            );
            if res.is_null() {
                // Fall back to environment locale if en_US.UTF-8 is unavailable.
                libc::setlocale(
                    libc::LC_NUMERIC,
                    b"\0".as_ptr() as *const std::os::raw::c_char,
                );
            }
        }

        let lib = MpvLibrary::load().expect("MpvLibrary::load should succeed");
        let handle = lib
            .create()
            .expect("MpvLibrary::create must succeed after non-C LC_NUMERIC");
        assert!(!handle.is_null());
        unsafe {
            lib.terminate_destroy(handle);
        }
    }

    #[test]
    fn serde_contracts_match_camel_case_and_screaming_enums() {
        let mut snap = PlayerControllerSnapshot::default();
        snap.state = PlayerLifecycleState::Playing;
        snap.is_playing = true;
        snap.position_ms = 12_345;
        snap.duration_ms = 90_000;
        snap.active_segment = Some(PlaybackSegmentMarker {
            segment_type: PlaybackSegmentType::Intro,
            start_ms: 5_000,
            end_ms: 30_000,
        });
        snap.live_channel_epg = Some(LiveChannelEpg {
            current_title: Some("Show A".to_string()),
            next_title: Some("Show B".to_string()),
            remaining_min: Some(25),
        });
        snap.telemetry.engine = PlayerEngineKind::LibmpvDesktop;
        snap.telemetry.subtitle_render_mode = ActiveSubtitleRenderMode::Jassub;
        snap.telemetry.dropped_frames = 3;
        snap.telemetry.reconnect_count = 1;

        let json = serde_json::to_value(&snap).expect("serialize snapshot");
        assert_eq!(json["state"], "PLAYING");
        assert_eq!(json["isPlaying"], true);
        assert_eq!(json["positionMs"], 12_345);
        assert_eq!(json["durationMs"], 90_000);
        assert_eq!(json["activeSegment"]["type"], "INTRO");
        assert_eq!(json["activeSegment"]["startMs"], 5_000);
        assert_eq!(json["activeSegment"]["endMs"], 30_000);
        assert_eq!(json["liveChannelEpg"]["currentTitle"], "Show A");
        assert_eq!(json["telemetry"]["engine"], "LIBMPV_DESKTOP");
        assert_eq!(json["telemetry"]["subtitleRenderMode"], "JASSUB");
        assert_eq!(json["telemetry"]["ramTier"], "HIGH");
        assert_eq!(json["telemetry"]["reconnectCount"], 1);
        assert_eq!(json["isBlockedByConcurrentLimit"], false);

        let roundtrip: PlayerControllerSnapshot =
            serde_json::from_value(json).expect("deserialize snapshot");
        assert_eq!(roundtrip, snap);

        // VideoZoomMode exact strings
        assert_eq!(serde_json::to_string(&VideoZoomMode::Contain).unwrap(), "\"contain\"");
        assert_eq!(serde_json::to_string(&VideoZoomMode::Fill).unwrap(), "\"fill\"");
        assert_eq!(serde_json::to_string(&VideoZoomMode::Zoom219).unwrap(), "\"zoom219\"");
    }

    #[test]
    fn zoom_mode_properties_match_spec() {
        let contain = zoom_mode_properties(VideoZoomMode::Contain);
        assert_eq!(contain.panscan, "0.0");
        assert_eq!(contain.keepaspect, "yes");
        assert_eq!(contain.video_zoom, "0.0");

        let fill = zoom_mode_properties(VideoZoomMode::Fill);
        assert_eq!(fill.panscan, "1.0");
        assert_eq!(fill.keepaspect, "yes");
        assert_eq!(fill.video_zoom, "0.0");

        let z219 = zoom_mode_properties(VideoZoomMode::Zoom219);
        assert_eq!(z219.panscan, "0.0");
        assert_eq!(z219.keepaspect, "yes");
        assert_eq!(z219.video_zoom, "0.41");
    }

    #[test]
    fn parse_track_list_and_video_params() {
        let tracks_json = r#"[
            {"id":1,"type":"video","codec":"hevc","demux-w":3840,"demux-h":2160,"default":true},
            {"id":1,"type":"audio","title":"Español","lang":"spa","codec":"eac3","demux-channel-count":6,"default":true},
            {"id":2,"type":"sub","title":"Forced","lang":"spa","codec":"ass","forced":true,"external":false}
        ]"#;
        let tracks = parse_mpv_track_list(tracks_json);
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].track_type, PlaybackTrackType::Video);
        assert_eq!(tracks[0].width, Some(3840));
        assert_eq!(tracks[1].track_type, PlaybackTrackType::Audio);
        assert_eq!(tracks[1].channels, Some(6));
        assert_eq!(tracks[2].track_type, PlaybackTrackType::Subtitle);
        assert_eq!(tracks[2].is_forced, Some(true));

        let params_json = r#"{"w":3840,"h":2160,"primaries":"bt.2020","gamma":"pq"}"#;
        let (res, hdr) = parse_mpv_video_params(params_json);
        assert_eq!(res.as_deref(), Some("3840x2160"));
        assert_eq!(hdr.as_deref(), Some("HDR10"));
    }

    #[tokio::test]
    async fn controller_fsm_controls_and_broadcast() {
        let mock = Arc::new(MockMpvBackend::new());
        let controller = MpvPlayerController::new(mock.clone());
        let mut rx = controller.subscribe();

        controller.attach_wid(0x12345).unwrap();
        assert_eq!(mock.snapshot().wid, Some(0x12345));

        controller.load(sample_vod_request()).await.unwrap();
        let snap = controller.get_snapshot();
        assert_eq!(snap.state, PlayerLifecycleState::Loading);
        assert_eq!(snap.position_ms, 15_000);
        assert_eq!(snap.duration_ms, 120_000);
        assert_eq!(
            snap.active_segment.map(|s| s.segment_type),
            Some(PlaybackSegmentType::Intro)
        );
        assert_eq!(mock.snapshot().last_start_pos_sec, Some(15.0));

        // Simulate mpv reporting file loaded + playback restart.
        mock.emit_event(MpvBackendEvent::FileLoaded);
        mock.emit_event(MpvBackendEvent::PlaybackRestart);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let snap = controller.get_snapshot();
        assert_eq!(snap.state, PlayerLifecycleState::Playing);
        assert!(snap.is_playing);
        assert!(!snap.is_buffering);

        // Toggle pause / play
        controller.toggle_play_pause().await.unwrap();
        assert_eq!(controller.get_snapshot().state, PlayerLifecycleState::Paused);
        assert!(mock.snapshot().paused);

        controller.toggle_play_pause().await.unwrap();
        assert_eq!(controller.get_snapshot().state, PlayerLifecycleState::Playing);
        assert!(!mock.snapshot().paused);

        // Volume / mute / speed / zoom
        controller.set_volume(0.65);
        assert!((controller.get_snapshot().volume - 0.65).abs() < 1e-6);
        assert!((mock.snapshot().volume_pct - 65.0).abs() < 1e-6);

        controller.set_muted(true);
        assert!(controller.get_snapshot().is_muted);
        assert!(mock.snapshot().muted);

        controller.set_playback_rate(1.5);
        assert!((controller.get_snapshot().playback_rate - 1.5).abs() < 1e-6);
        assert!((mock.snapshot().speed - 1.5).abs() < 1e-6);

        controller.set_zoom_mode(VideoZoomMode::Zoom219).await.unwrap();
        assert_eq!(mock.snapshot().zoom_properties.unwrap().video_zoom, "0.41");
        assert_eq!(controller.get_zoom_mode(), VideoZoomMode::Zoom219);

        // Tracks
        controller.select_audio_track(3).await.unwrap();
        assert_eq!(controller.get_snapshot().active_audio_track_index, Some(3));
        assert_eq!(mock.snapshot().audio_track, Some(3));

        controller.select_subtitle_track(None).await.unwrap();
        assert_eq!(controller.get_snapshot().active_subtitle_track_index, None);
        assert_eq!(
            controller.get_snapshot().telemetry.subtitle_render_mode,
            ActiveSubtitleRenderMode::Off
        );

        // Force stop and reset concurrent block
        controller.force_stop(Some("Max streams".to_string())).await.unwrap();
        let blocked = controller.get_snapshot();
        assert_eq!(blocked.state, PlayerLifecycleState::Error);
        assert_eq!(blocked.is_blocked_by_concurrent_limit, Some(true));
        assert_eq!(blocked.error_message.as_deref(), Some("Max streams"));

        controller.reset_concurrent_block();
        let reset = controller.get_snapshot();
        assert_eq!(reset.state, PlayerLifecycleState::Idle);
        assert_eq!(reset.is_blocked_by_concurrent_limit, Some(false));
        assert!(reset.error_message.is_none());

        // Ensure broadcast channel delivered snapshots.
        assert!(rx.try_recv().is_ok());

        controller.dispose().await;
        assert!(mock.snapshot().terminated);
        assert!(controller.play().await.is_err());
    }

    #[tokio::test]
    async fn segment_skip_and_seek_by() {
        let mock = Arc::new(MockMpvBackend::new());
        let controller = MpvPlayerController::new(mock.clone());
        controller.load(sample_vod_request()).await.unwrap();

        // Loaded at 15_000ms -> inside INTRO [10_000, 45_000)
        assert_eq!(
            controller.get_snapshot().active_segment.unwrap().segment_type,
            PlaybackSegmentType::Intro
        );

        controller.skip_active_segment().await.unwrap();
        let snap = controller.get_snapshot();
        assert_eq!(snap.position_ms, 45_000);
        assert!(snap.active_segment.is_none());
        assert_eq!(mock.snapshot().last_seek_sec, Some(45.0));

        controller.seek_by(60_000).await.unwrap();
        let snap = controller.get_snapshot();
        assert_eq!(snap.position_ms, 105_000);
        assert_eq!(
            snap.active_segment.unwrap().segment_type,
            PlaybackSegmentType::Outro
        );

        controller.seek_by(-200_000).await.unwrap();
        assert_eq!(controller.get_snapshot().position_ms, 0);

        controller.suspend().await.unwrap();
        controller.dispose().await;
    }

    #[tokio::test]
    async fn live_tv_reconnect_watchdog_exhausts_three_attempts() {
        let mock = Arc::new(MockMpvBackend::new());
        // Use tiny backoff delays so test runs in milliseconds.
        let controller = MpvPlayerController::with_backoff_ms(mock.clone(), [10, 15, 20]);
        controller.load(sample_live_request()).await.unwrap();
        assert_eq!(mock.snapshot().load_count, 1);

        // Fail all 3 reconnect loads.
        mock.set_fail_next_loads(3);
        mock.emit_event(MpvBackendEvent::EndFile {
            reason: MPV_END_FILE_REASON_ERROR,
            error: -13,
        });

        tokio::time::sleep(Duration::from_millis(200)).await;

        let snap = controller.get_snapshot();
        assert_eq!(snap.telemetry.reconnect_count, 3);
        assert_eq!(snap.state, PlayerLifecycleState::Error);
        assert!(snap.error_message.unwrap_or_default().contains("3 reconnect"));
        assert_eq!(mock.snapshot().load_count, 4); // initial + 3 retries

        controller.dispose().await;
    }

    #[tokio::test]
    async fn live_tv_reconnect_watchdog_recovers_on_second_attempt() {
        let mock = Arc::new(MockMpvBackend::new());
        let controller = MpvPlayerController::with_backoff_ms(mock.clone(), [10, 15, 20]);
        controller.load(sample_live_request()).await.unwrap();

        // Fail first retry, succeed on second retry.
        mock.set_fail_next_loads(1);
        mock.emit_event(MpvBackendEvent::EndFile {
            reason: MPV_END_FILE_REASON_EOF,
            error: 0,
        });

        tokio::time::sleep(Duration::from_millis(120)).await;
        mock.emit_event(MpvBackendEvent::PlaybackRestart);
        tokio::time::sleep(Duration::from_millis(30)).await;

        let snap = controller.get_snapshot();
        assert_eq!(snap.telemetry.reconnect_count, 2);
        assert_eq!(snap.state, PlayerLifecycleState::Playing);
        assert!(snap.is_playing);
        assert_eq!(mock.snapshot().load_count, 3); // initial + 1 failed + 1 ok

        controller.dispose().await;
    }

    #[tokio::test]
    async fn headers_before_load_and_external_subs_and_tracks_after_file_loaded() {
        let mock = Arc::new(MockMpvBackend::new());
        let controller = MpvPlayerController::new(mock.clone());

        let mut req = sample_vod_request();
        req.http_headers = vec!["X-Emby-Token: test-token".to_string()];
        req.external_subtitles = vec![ExternalSubtitle {
            url: "http://127.0.0.1:8096/sub.srt".to_string(),
            title: Some("English".to_string()),
            language: Some("eng".to_string()),
            codec: Some("srt".to_string()),
        }];
        req.audio_track_index = Some(2);
        req.subtitle_track_index = Some(3);

        controller.load(req).await.unwrap();
        let before = mock.snapshot();
        assert_eq!(
            before.operations_log,
            vec!["set_http_headers", "load_url"],
            "http headers must be set before loadfile and tracks/subs must wait for FileLoaded"
        );
        assert_eq!(before.http_headers, vec!["X-Emby-Token: test-token"]);
        assert!(before.external_subtitles.is_empty());
        assert_eq!(before.audio_track, None);
        assert_eq!(before.subtitle_track, None);

        mock.emit_event(MpvBackendEvent::FileLoaded);
        tokio::time::sleep(Duration::from_millis(30)).await;

        let after = mock.snapshot();
        assert_eq!(
            after.operations_log,
            vec![
                "set_http_headers",
                "load_url",
                "sub-add:http://127.0.0.1:8096/sub.srt",
                "aid:2",
                "sid:3",
            ]
        );
        assert_eq!(after.audio_track, Some(2));
        assert_eq!(after.subtitle_track, Some(3));
        assert_eq!(after.external_subtitles.len(), 1);

        // stop() clears state without preventing a subsequent load()
        controller.stop().await.unwrap();
        let stopped = controller.get_snapshot();
        assert_eq!(stopped.state, PlayerLifecycleState::Idle);
        assert_eq!(stopped.active_audio_track_index, None);
        assert_eq!(stopped.active_subtitle_track_index, None);

        controller.load(sample_vod_request()).await.unwrap();
        assert_eq!(controller.get_snapshot().state, PlayerLifecycleState::Loading);

        controller.dispose().await;
    }

    fn make_track(
        id: i64,
        track_type: PlaybackTrackType,
        lang: Option<&str>,
        label: &str,
        is_default: bool,
        is_forced: bool,
    ) -> PlaybackTrack {
        PlaybackTrack {
            id: format!("{track_type:?}-{id}"),
            index: id,
            track_type,
            label: label.to_string(),
            language: lang.map(str::to_string),
            codec: None,
            is_default: Some(is_default),
            is_forced: Some(is_forced),
            is_external: Some(false),
            channels: None,
            bitrate: None,
            width: None,
            height: None,
            video_range_type: None,
            delivery_url: None,
        }
    }

    #[test]
    fn preferred_language_matching_helpers() {
        let tracks = vec![
            make_track(1, PlaybackTrackType::Audio, Some("jpn"), "Japanese", true, false),
            make_track(2, PlaybackTrackType::Audio, Some("eng"), "English", false, false),
            make_track(3, PlaybackTrackType::Audio, Some("spa"), "Español Latino", false, false),
            make_track(1, PlaybackTrackType::Subtitle, Some("spa"), "Spanish Forced", false, true),
            make_track(2, PlaybackTrackType::Subtitle, Some("spa"), "Spanish Full", false, false),
            make_track(3, PlaybackTrackType::Subtitle, Some("eng"), "English", true, false),
            make_track(4, PlaybackTrackType::Subtitle, Some("jpn"), "Japanese", false, false),
        ];

        // es -> spa (audio and subtitle preferring non-forced)
        assert_eq!(match_preferred_audio_track(&tracks, "es"), Some(3));
        assert_eq!(match_preferred_subtitle_track(&tracks, "es"), Some(Some(2)));

        // ja -> jpn
        assert_eq!(match_preferred_audio_track(&tracks, "ja"), Some(1));
        assert_eq!(match_preferred_subtitle_track(&tracks, "ja"), Some(Some(4)));

        // en -> eng
        assert_eq!(match_preferred_audio_track(&tracks, "en"), Some(2));
        assert_eq!(match_preferred_subtitle_track(&tracks, "en"), Some(Some(3)));

        // label fallback
        let label_only = vec![
            make_track(1, PlaybackTrackType::Audio, None, "English Stereo", true, false),
            make_track(2, PlaybackTrackType::Audio, None, "Latino 5.1", false, false),
        ];
        assert_eq!(match_preferred_audio_track(&label_only, "es"), Some(2));

        // forced fallback when only forced subtitle exists
        let forced_only = vec![make_track(
            7,
            PlaybackTrackType::Subtitle,
            Some("spa"),
            "Español Forzado",
            false,
            true,
        )];
        assert_eq!(match_preferred_subtitle_track(&forced_only, "es"), Some(Some(7)));

        // off -> Some(None)
        assert_eq!(match_preferred_subtitle_track(&tracks, "off"), Some(None));

        // original -> unforced (None)
        assert_eq!(match_preferred_audio_track(&tracks, "original"), None);
        assert_eq!(match_preferred_subtitle_track(&tracks, "original"), None);
    }

    #[tokio::test]
    async fn controller_auto_selects_preferred_languages_on_track_list() {
        let mock = Arc::new(MockMpvBackend::new());
        let controller = MpvPlayerController::new(mock.clone());

        let mut req = sample_vod_request();
        req.audio_track_index = None;
        req.subtitle_track_index = None;
        req.preferred_audio_language = Some("es".to_string());
        req.preferred_subtitle_language = Some("ja".to_string());

        controller.load(req).await.unwrap();
        mock.emit_event(MpvBackendEvent::FileLoaded);
        mock.emit_event(MpvBackendEvent::PropertyChanged {
            name: "track-list".to_string(),
            value: MpvPropertyValue::String(
                r#"[
                    {"id":1,"type":"audio","lang":"jpn","title":"Japanese","default":true},
                    {"id":2,"type":"audio","lang":"spa","title":"Español"},
                    {"id":3,"type":"sub","lang":"jpn","title":"Japanese"},
                    {"id":4,"type":"sub","lang":"spa","title":"Spanish","forced":true}
                ]"#
                .to_string(),
            ),
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        let state = mock.snapshot();
        assert_eq!(state.audio_track, Some(2));
        assert_eq!(state.subtitle_track, Some(3));
        assert_eq!(controller.get_snapshot().active_audio_track_index, Some(2));
        assert_eq!(controller.get_snapshot().active_subtitle_track_index, Some(3));
        assert_eq!(
            controller.get_snapshot().telemetry.subtitle_render_mode,
            ActiveSubtitleRenderMode::NativeText
        );

        // Verify "off" sends sid=no on FileLoaded
        let mut off_req = sample_vod_request();
        off_req.audio_track_index = None;
        off_req.subtitle_track_index = None;
        off_req.preferred_audio_language = Some("original".to_string());
        off_req.preferred_subtitle_language = Some("off".to_string());

        let mock2 = Arc::new(MockMpvBackend::new());
        let controller2 = MpvPlayerController::new(mock2.clone());
        controller2.load(off_req).await.unwrap();
        mock2.emit_event(MpvBackendEvent::FileLoaded);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let state2 = mock2.snapshot();
        assert_eq!(state2.audio_track, None);
        assert!(state2.operations_log.iter().any(|op| op == "sid:no"));

        controller.dispose().await;
        controller2.dispose().await;
    }
}
