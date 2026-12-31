pub mod client;
pub mod device_profile;
pub mod dto;
pub mod error;
pub mod ratings;
pub mod session_ws;
pub mod setup;

pub use client::{
    DirectStreamUrlOptions, GetLiveTvProgramsOptions, GetPlaybackInfoOptions, ImageUrlOptions,
    ItemsFilterOptions, JellyfinClient, JellyfinClientConfig,
};
pub use device_profile::{
    build_desktop_mpv_device_profile, build_desktop_mpv_device_profile_with_bitrate,
};
pub use dto::{
    AuthResult, BaseItemDto, ItemsQueryResult, JellyfinSessionInfo, JellyfinSystemInfo,
    JellyfinUserConfiguration, JellyfinUserDto, LiveTvChannelDto, LiveTvProgramDto, MediaSegment,
    MediaSegmentDto, MediaSourceDto, MediaStreamDto, PlaybackInfoResponse,
    PlaybackProgressInfoDto, PlaybackStartInfoDto, PlaybackStopInfoDto, QueryFiltersDto,
    QuickConnectResult, RatingSummary, RottenTomatoesStatus, SegmentSource, SegmentType,
    ServerRecord, ServerUser, SessionAlert, SyncPlayCommand, SyncPlayCommandType, SyncPlayEvent,
    SyncPlayGroupInfo,
};
pub use error::{is_concurrent_limit_body, JellyfinError};
pub use ratings::{EnrichedRatingsRequest, RatingsConfig, RatingsRepository, RATINGS_CACHE_TTL_MS};
pub use session_ws::{
    build_socket_url, contains_unauthorized_token, is_concurrent_block_text, parse_socket_message,
    ParsedSocketMessage, SessionEventManager, SessionEventManagerConfig,
};
pub use setup::{
    build_deterministic_offline_server_id, MemoryKvStore, SetupConfig, SetupRepository,
    StringKvStore,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_server(
        handler: impl Fn(String, String, String) -> (u16, &'static str, String) + Send + Sync + 'static,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_string();
                    let path = parts.next().unwrap_or("/").to_string();
                    let body = req
                        .split("\r\n\r\n")
                        .nth(1)
                        .unwrap_or("")
                        .to_string();

                    let (status, reason, resp_body) = handler(method, path, body);
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });

        (format!("http://{addr}"), handle)
    }

    #[test]
    fn dto_serde_roundtrip_pascal_and_camel() {
        let sys_json = json!({
            "Id": "srv-1",
            "ServerName": "JellyX",
            "Version": "10.9.11",
            "StartupWizardCompleted": true
        });
        let sys: JellyfinSystemInfo = serde_json::from_value(sys_json).unwrap();
        assert_eq!(sys.id, "srv-1");
        assert_eq!(sys.server_name, "JellyX");

        let server = ServerRecord {
            server_id: "srv-1".into(),
            name: "JellyX".into(),
            addresses: vec!["https://demo.jellyx.tv".into()],
            active_address: "https://demo.jellyx.tv".into(),
            is_offline_placeholder: false,
            user: Some(ServerUser {
                id: "u1".into(),
                name: "axel".into(),
                access_token: "tok123".into(),
            }),
        };
        let sv = serde_json::to_value(&server).unwrap();
        assert_eq!(sv["serverId"], "srv-1");
        assert_eq!(sv["activeAddress"], "https://demo.jellyx.tv");
        assert_eq!(sv["isOfflinePlaceholder"], false);
        assert_eq!(sv["user"]["accessToken"], "tok123");

        let alert = SessionAlert::DisplayMessage {
            header: "Limite".into(),
            text: "Demasiadas pantallas".into(),
            timeout_ms: Some(5000),
            is_concurrent_stream_block: true,
        };
        let av = serde_json::to_value(&alert).unwrap();
        assert_eq!(av["kind"], "DisplayMessage");
        assert_eq!(av["isConcurrentStreamBlock"], true);
        assert_eq!(av["timeoutMs"], 5000);

        let sp = SyncPlayEvent::Command {
            command: "Seek".into(),
            position_ticks: Some(123_456),
            when: None,
        };
        let spv = serde_json::to_value(&sp).unwrap();
        assert_eq!(spv["kind"], "Command");
        assert_eq!(spv["positionTicks"], 123_456);
    }

    #[test]
    fn auth_header_format_and_sanitization() {
        let mut cfg = JellyfinClientConfig::new("Linux \"Box\"\n", "dev-01");
        cfg.access_token = Some("abc\r\n123".into());
        let client = JellyfinClient::new(cfg).unwrap();
        let hdr = client.build_authorization_header();
        assert_eq!(
            hdr,
            format!(
                "MediaBrowser Client=\"JellyX Desktop\", Device=\"Linux Box\", DeviceId=\"dev-01\", Version=\"{}\", Token=\"abc123\"",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    #[test]
    fn error_ipc_payload_and_concurrent_block_detection() {
        let err403 = JellyfinError::from_http_status(
            403,
            "Forbidden".into(),
            "https://s/Items/1/PlaybackInfo".into(),
            "PlaybackBlockedException: concurrent stream limit reached".into(),
        );
        assert!(err403.is_concurrent_limit_blocked());
        assert_eq!(err403.status(), Some(403));
        let payload = err403.to_ipc_payload();
        assert_eq!(payload["kind"], "ConcurrentLimitBlocked");
        assert_eq!(payload["status"], 403);

        let err401 = JellyfinError::from_http_status(
            401,
            "Unauthorized".into(),
            "https://s/Users/Me".into(),
            "Invalid token".into(),
        );
        assert!(err401.is_unauthorized());
        let p401 = err401.to_ipc_payload();
        assert_eq!(p401["kind"], "Http");
        assert_eq!(p401["status"], 401);
    }

    #[test]
    fn device_profile_contains_full_direct_play_and_hls_fallback() {
        let profile = build_desktop_mpv_device_profile();
        let video_dp = &profile["DirectPlayProfiles"][0];
        let containers = video_dp["Container"].as_str().unwrap();
        for c in ["mkv", "mp4", "m4v", "mov", "webm", "ts", "m2ts", "avi", "ogg", "flac", "mp3"] {
            assert!(containers.split(',').any(|x| x == c), "missing container {c}");
        }
        let vcodecs = video_dp["VideoCodec"].as_str().unwrap();
        for vc in ["h264", "hevc", "h265", "av1", "vp9", "vp8", "mpeg2video", "mpeg4", "vc1"] {
            assert!(vcodecs.split(',').any(|x| x == vc), "missing video codec {vc}");
        }
        let acodecs = video_dp["AudioCodec"].as_str().unwrap();
        for ac in ["aac", "ac3", "eac3", "dts", "dca", "truehd", "flac", "opus", "vorbis", "mp3", "pcm", "lpcm"] {
            assert!(acodecs.split(',').any(|x| x == ac), "missing audio codec {ac}");
        }
        let subs = profile["SubtitleProfiles"].as_array().unwrap();
        for fmt in ["ass", "ssa", "srt", "subrip", "vtt", "webvtt", "pgs", "pgssub", "dvdsub"] {
            assert!(
                subs.iter().any(|s| s["Format"] == fmt && s["Method"] == "External"),
                "missing external sub {fmt}"
            );
            assert!(
                subs.iter().any(|s| s["Format"] == fmt && s["Method"] == "Embed"),
                "missing embed sub {fmt}"
            );
        }
        let trans = &profile["TranscodingProfiles"][0];
        assert_eq!(trans["Protocol"], "hls");
        assert_eq!(trans["Container"], "ts");
        assert_eq!(trans["VideoCodec"], "h264");
        assert_eq!(trans["AudioCodec"], "aac");
    }

    #[test]
    fn deterministic_offline_server_id_matches_uuid_v3() {
        let a = build_deterministic_offline_server_id("https://demo.jellyx.tv/");
        let b = build_deterministic_offline_server_id("https://demo.jellyx.tv");
        let c = build_deterministic_offline_server_id("http://203.0.113.10:8096");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "3"); // UUIDv3 version nibble
        let variant = u8::from_str_radix(&a[19..20], 16).unwrap();
        assert_eq!(variant & 0b1100, 0b1000); // RFC 4122 variant
    }

    #[test]
    fn ws_url_and_message_parsing() {
        let url = build_socket_url("https://tv.jellyx.tv/", "tok 1", "dev/2").unwrap();
        assert_eq!(url, "wss://tv.jellyx.tv/socket?api_key=tok%201&deviceId=dev%2F2");

        assert!(matches!(
            parse_socket_message(r#"{"MessageType":"ForceKeepAlive","Data":60}"#),
            ParsedSocketMessage::ForceKeepAlive
        ));

        match parse_socket_message(
            r#"{"MessageType":"GeneralCommand","Data":{"Name":"DisplayMessage","Arguments":{"Header":"Alerta","Text":"Exceso de pantallas simultáneas","TimeoutMs":"8000"}}}"#,
        ) {
            ParsedSocketMessage::Alert(SessionAlert::DisplayMessage {
                header,
                timeout_ms,
                is_concurrent_stream_block,
                ..
            }) => {
                assert_eq!(header, "Alerta");
                assert_eq!(timeout_ms, Some(8000));
                assert!(is_concurrent_stream_block);
            }
            other => panic!("unexpected parse result: {other:?}"),
        }

        assert!(matches!(
            parse_socket_message(r#"{"MessageType":"Playstate","Data":{"Command":"Stop"}}"#),
            ParsedSocketMessage::Alert(SessionAlert::ForceStopPlayback)
        ));

        assert!(matches!(
            parse_socket_message(r#"{"MessageType":"UserDataChanged","Data":{"UserId":"u1"}}"#),
            ParsedSocketMessage::UserDataChanged(_)
        ));

        match parse_socket_message(
            r#"{"MessageType":"SyncPlayCommand","Data":{"Command":"Pause","PositionTicks":42}}"#,
        ) {
            ParsedSocketMessage::SyncPlay(SyncPlayEvent::Command {
                command,
                position_ticks,
                ..
            }) => {
                assert_eq!(command, "Pause");
                assert_eq!(position_ticks, Some(42));
            }
            other => panic!("unexpected syncplay result: {other:?}"),
        }

        assert!(matches!(
            parse_socket_message(r#"{"MessageType":"SessionEnded","Data":{"Reason":"Revoked"}}"#),
            ParsedSocketMessage::SessionEnded(_)
        ));
    }

    #[tokio::test]
    async fn ratings_native_and_fallback_and_cache() {
        let store = Arc::new(MemoryKvStore::new());
        let repo = RatingsRepository::new(RatingsConfig::default(), Some(store));
        assert_eq!(repo.max_concurrency(), 3);

        let native = repo.extract_native_ratings(Some(8.2), Some(58.0));
        assert_eq!(native.imdb_rating, Some(8.2));
        assert_eq!(native.rt_critic_percentage, Some(58));
        assert_eq!(native.rt_critic_status, Some(RottenTomatoesStatus::Rotten));

        let fresh = repo.extract_native_ratings(Some(8.7), Some(92.4));
        assert_eq!(fresh.rt_critic_percentage, Some(92));
        assert_eq!(fresh.rt_critic_status, Some(RottenTomatoesStatus::Fresh));

        let mut provider_ids = HashMap::new();
        provider_ids.insert("Tmdb".into(), "550".into());
        let enriched = repo
            .get_enriched_ratings(EnrichedRatingsRequest {
                item_id: "item-1".into(),
                community_rating: Some(8.4),
                critic_rating: Some(79.0),
                provider_ids: Some(provider_ids),
                is_series: false,
            })
            .await;
        assert_eq!(enriched.tmdb_percentage, Some(84));
        assert_eq!(enriched.rt_critic_status, Some(RottenTomatoesStatus::Fresh));
    }

    #[tokio::test]
    async fn setup_failover_and_reconcile_and_client_endpoints() {
        let (good_url, srv_handle) = spawn_mock_server(|method, path, _body| {
            if path == "/System/Info/Public" {
                return (
                    200,
                    "OK",
                    json!({"Id": "real-srv-42", "ServerName": "Home Server"}).to_string(),
                );
            }
            if method == "POST" && path == "/Users/AuthenticateByName" {
                return (
                    200,
                    "OK",
                    json!({
                        "User": {"Id": "user-1", "Name": "axel"},
                        "AccessToken": "token-xyz",
                        "ServerId": "real-srv-42"
                    })
                    .to_string(),
                );
            }
            if method == "POST" && path == "/Items/m1/PlaybackInfo" {
                return (
                    403,
                    "Forbidden",
                    "PlaybackBlockedException: limit exceeded".to_string(),
                );
            }
            (404, "Not Found", "{}".to_string())
        })
        .await;

        let bad_url = "http://127.0.0.1:9".to_string(); // closed port for failover
        let cfg = JellyfinClientConfig::new("TestDesktop", "dev-99");
        let client = JellyfinClient::new(cfg).unwrap();
        let store = Arc::new(MemoryKvStore::new());
        let setup = SetupRepository::new(
            client.clone(),
            store,
            SetupConfig {
                default_server_url: Some(bad_url.clone()),
                fallback_server_url: Some(good_url.clone()),
                default_server_name: Some("Jellyx.tv".into()),
            },
        );

        assert!(setup.seed_default_server().await);
        let seeded = setup.get_current_server().unwrap();
        assert_eq!(seeded.server_id, "real-srv-42");
        assert_eq!(seeded.active_address, good_url);
        assert!(!seeded.is_offline_placeholder);

        let authed = setup.login("axel", "secret").await.unwrap();
        assert_eq!(authed.user.unwrap().access_token, "token-xyz");

        let pb_err = client
            .get_playback_info("m1", GetPlaybackInfoOptions::default())
            .await
            .unwrap_err();
        assert!(pb_err.is_concurrent_limit_blocked());

        setup.clear_user_credentials(None);
        assert!(setup.get_current_server().unwrap().user.is_none());

        srv_handle.abort();
    }

    #[test]
    fn format_error_chain_concatenates_sources() {
        use std::fmt;

        #[derive(Debug)]
        struct ChainErr {
            msg: &'static str,
            src: Option<Box<dyn std::error::Error + 'static>>,
        }

        impl fmt::Display for ChainErr {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.msg)
            }
        }

        impl std::error::Error for ChainErr {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.src.as_deref()
            }
        }

        let single = ChainErr {
            msg: "root failure",
            src: None,
        };
        assert_eq!(client::format_error_chain(&single), "root failure");

        let chained = ChainErr {
            msg: "request failed",
            src: Some(Box::new(ChainErr {
                msg: "connection reset",
                src: Some(Box::new(ChainErr {
                    msg: "broken pipe",
                    src: None,
                })),
            })),
        };
        assert_eq!(
            client::format_error_chain(&chained),
            "request failed: connection reset: broken pipe"
        );
    }

    #[test]
    fn is_retryable_request_matches_safe_endpoints() {
        use reqwest::Method;

        assert!(client::is_retryable_request(&Method::GET, "/Users/Me"));
        assert!(client::is_retryable_request(&Method::GET, "/Items/123"));
        assert!(client::is_retryable_request(
            &Method::POST,
            "/Items/abc-123/PlaybackInfo"
        ));
        assert!(client::is_retryable_request(
            &Method::POST,
            "/Sessions/Capabilities/Full"
        ));
        assert!(client::is_retryable_request(
            &Method::POST,
            "/Sessions/Playing"
        ));
        assert!(client::is_retryable_request(
            &Method::POST,
            "/Sessions/Playing/Progress"
        ));

        assert!(!client::is_retryable_request(
            &Method::POST,
            "/Users/AuthenticateByName"
        ));
        assert!(!client::is_retryable_request(
            &Method::POST,
            "/Users/u1/FavoriteItems/m1"
        ));
        assert!(!client::is_retryable_request(
            &Method::DELETE,
            "/Users/u1/PlayedItems/m1"
        ));
        assert!(!client::is_retryable_request(
            &Method::POST,
            "/SyncPlay/Seek"
        ));
    }
}
