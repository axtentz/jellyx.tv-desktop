use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use parking_lot::RwLock;
use reqwest::{header, Client, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use tracing::{debug, warn};
use url::form_urlencoded;

use crate::device_profile::build_desktop_mpv_device_profile;
use crate::dto::{
    AuthResult, BaseItemDto, ItemsQueryResult, JellyfinSystemInfo, JellyfinUserDto,
    LiveTvChannelDto, LiveTvProgramDto, MediaSegment, MediaSegmentDto, PlaybackInfoResponse,
    PlaybackProgressInfoDto, PlaybackStartInfoDto, PlaybackStopInfoDto, QueryFiltersDto,
    QuickConnectResult, SegmentSource, SegmentType, SyncPlayCommand, SyncPlayCommandType,
    SyncPlayGroupInfo,
};
use crate::error::JellyfinError;

pub const DEFAULT_CLIENT_NAME: &str = "JellyX Desktop";
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const INTRO_SKIPPER_TIMEOUT_MS: u64 = 3_000;
pub const LIVE_TV_PROGRAM_CHUNK_SIZE: usize = 40;
pub const STUDIOS_DEFAULT_PAGE_SIZE: u32 = 200;
pub const STUDIOS_MAX_PAGES: u32 = 25;
pub const DEFAULT_EPG_WINDOW_HOURS: i64 = 12;
pub const DEFAULT_LATEST_LIMIT: u32 = 16;
const TICKS_PER_MS: f64 = 10_000.0;

#[derive(Debug, Clone)]
pub struct JellyfinClientConfig {
    pub base_url: Option<String>,
    pub access_token: Option<String>,
    pub user_id: Option<String>,
    pub client_name: String,
    pub device_name: String,
    pub device_id: String,
    pub version: String,
    pub default_timeout_ms: u64,
}

impl JellyfinClientConfig {
    pub fn new(device_name: impl Into<String>, device_id: impl Into<String>) -> Self {
        Self {
            base_url: None,
            access_token: None,
            user_id: None,
            client_name: DEFAULT_CLIENT_NAME.to_string(),
            device_name: device_name.into(),
            device_id: device_id.into(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            default_timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ItemsFilterOptions {
    pub user_id: Option<String>,
    pub parent_id: Option<String>,
    pub include_item_types: Option<Vec<String>>,
    pub exclude_item_types: Option<Vec<String>>,
    pub recursive: Option<bool>,
    pub genres: Option<Vec<String>>,
    pub studios: Option<Vec<String>>,
    pub studio_ids: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub filters: Option<Vec<String>>,
    pub sort_by: Option<Vec<String>>,
    pub sort_order: Option<Vec<String>>,
    pub start_index: Option<u32>,
    pub limit: Option<u32>,
    pub ids: Option<Vec<String>>,
    pub fields: Option<Vec<String>>,
    pub person_ids: Option<Vec<String>>,
    pub search_term: Option<String>,
    pub max_premiere_date: Option<String>,
    pub min_premiere_date: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct GetLiveTvProgramsOptions {
    pub user_id: Option<String>,
    pub channel_ids: Option<Vec<String>>,
    pub window_hours: Option<i64>,
    pub min_end_date: Option<String>,
    pub max_start_date: Option<String>,
    pub limit: Option<u32>,
    pub fields: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct GetPlaybackInfoOptions {
    pub user_id: Option<String>,
    pub max_streaming_bitrate: Option<u64>,
    pub start_time_ticks: Option<i64>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
    pub media_source_id: Option<String>,
    pub live_stream_id: Option<String>,
    pub enable_direct_play: Option<bool>,
    pub enable_direct_stream: Option<bool>,
    pub enable_transcoding: Option<bool>,
    pub allow_video_stream_copy: Option<bool>,
    pub allow_audio_stream_copy: Option<bool>,
    pub auto_open_live_stream: Option<bool>,
    pub device_profile: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct ImageUrlOptions {
    pub image_type: Option<String>,
    pub tag: Option<String>,
    pub max_width: Option<u32>,
    pub fill_width: Option<u32>,
    pub fill_height: Option<u32>,
    pub quality: Option<u32>,
    pub format: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DirectStreamUrlOptions {
    pub container: Option<String>,
    pub play_session_id: Option<String>,
    pub live_stream_id: Option<String>,
    pub tag: Option<String>,
}

type UnauthorizedHandler = Arc<dyn Fn(&JellyfinError) + Send + Sync>;
type NetworkErrorHandler = Arc<dyn Fn(&str, &str, Option<u16>) + Send + Sync>;

const NETWORK_RETRY_DELAYS_MS: [u64; 2] = [150, 400];

pub(crate) fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

pub(crate) fn is_retryable_request(method: &Method, normalized_path: &str) -> bool {
    method == Method::GET
        || normalized_path.contains("/PlaybackInfo")
        || normalized_path.starts_with("/Sessions/Capabilities")
        || normalized_path.starts_with("/Sessions/Playing")
}

struct ClientState {
    base_url: String,
    access_token: Option<String>,
    user_id: Option<String>,
    unauthorized_handler: Option<UnauthorizedHandler>,
    network_error_handler: Option<NetworkErrorHandler>,
}

#[derive(Clone)]
pub struct JellyfinClient {
    http: Client,
    state: Arc<RwLock<ClientState>>,
    client_name: String,
    device_name: String,
    device_id: String,
    version: String,
    default_timeout_ms: u64,
}

impl JellyfinClient {
    pub fn new(config: JellyfinClientConfig) -> Result<Self, JellyfinError> {
        let timeout_ms = if config.default_timeout_ms > 0 {
            config.default_timeout_ms
        } else {
            DEFAULT_TIMEOUT_MS
        };

        let http = Client::builder()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(20))
            .tcp_keepalive(Duration::from_secs(25))
            .http2_keep_alive_interval(Duration::from_secs(20))
            .http2_keep_alive_timeout(Duration::from_secs(10))
            .http2_keep_alive_while_idle(true)
            .connect_timeout(Duration::from_millis(timeout_ms))
            .timeout(Duration::from_millis(timeout_ms))
            .build()
            .map_err(|e| JellyfinError::Network(format!("Failed to build HTTP client: {e}")))?;

        Ok(Self {
            http,
            state: Arc::new(RwLock::new(ClientState {
                base_url: config
                    .base_url
                    .as_deref()
                    .map(normalize_base_url)
                    .unwrap_or_default(),
                access_token: config.access_token.filter(|s| !s.is_empty()),
                user_id: config.user_id.filter(|s| !s.is_empty()),
                unauthorized_handler: None,
                network_error_handler: None,
            })),
            client_name: config.client_name,
            device_name: config.device_name,
            device_id: config.device_id,
            version: config.version,
            default_timeout_ms: timeout_ms,
        })
    }

    pub fn base_url(&self) -> String {
        self.state.read().base_url.clone()
    }

    pub fn set_base_url(&self, base_url: &str) {
        self.state.write().base_url = normalize_base_url(base_url);
    }

    pub fn access_token(&self) -> Option<String> {
        self.state.read().access_token.clone()
    }

    pub fn user_id(&self) -> Option<String> {
        self.state.read().user_id.clone()
    }

    pub fn set_auth(&self, access_token: Option<String>, user_id: Option<String>) {
        let mut st = self.state.write();
        let token = access_token.filter(|s| !s.is_empty());
        if token.is_none() {
            st.access_token = None;
            st.user_id = user_id.filter(|s| !s.is_empty());
        } else {
            st.access_token = token;
            if let Some(uid) = user_id {
                st.user_id = if uid.is_empty() { None } else { Some(uid) };
            }
        }
    }

    pub fn set_unauthorized_handler(&self, handler: Option<UnauthorizedHandler>) {
        self.state.write().unauthorized_handler = handler;
    }

    pub fn set_network_error_handler(&self, handler: Option<NetworkErrorHandler>) {
        self.state.write().network_error_handler = handler;
    }

    pub fn build_authorization_header(&self) -> String {
        let token = self.state.read().access_token.clone();
        self.build_authorization_header_with_token(token.as_deref())
    }

    fn build_authorization_header_with_token(&self, token: Option<&str>) -> String {
        let mut parts = vec![
            format!("Client=\"{}\"", sanitize_header_value(&self.client_name)),
            format!("Device=\"{}\"", sanitize_header_value(&self.device_name)),
            format!("DeviceId=\"{}\"", sanitize_header_value(&self.device_id)),
            format!("Version=\"{}\"", sanitize_header_value(&self.version)),
        ];
        if let Some(tok) = token {
            let clean = sanitize_header_value(tok);
            if !clean.is_empty() {
                parts.push(format!("Token=\"{clean}\""));
            }
        }
        format!("MediaBrowser {}", parts.join(", "))
    }

    fn require_base_url(&self, override_url: Option<&str>) -> Result<String, JellyfinError> {
        let resolved = match override_url {
            Some(u) if !u.trim().is_empty() => normalize_base_url(u),
            _ => self.state.read().base_url.clone(),
        };
        if resolved.is_empty() {
            return Err(JellyfinError::Other(
                "Jellyfin baseUrl is not configured.".to_string(),
            ));
        }
        Ok(resolved)
    }

    fn require_user_id(&self, override_user_id: Option<&str>) -> Result<String, JellyfinError> {
        if let Some(uid) = override_user_id {
            if !uid.trim().is_empty() {
                return Ok(uid.trim().to_string());
            }
        }
        self.state
            .read()
            .user_id
            .clone()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| JellyfinError::Auth("Jellyfin userId is not configured.".to_string()))
    }

    async fn request_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout_ms: Option<u64>,
        base_url_override: Option<&str>,
        skip_unauthorized_handler: bool,
    ) -> Result<T, JellyfinError> {
        let text = self
            .request_text(
                method,
                path,
                body,
                timeout_ms,
                base_url_override,
                skip_unauthorized_handler,
            )
            .await?;
        serde_json::from_str::<T>(&text).map_err(|e| {
            JellyfinError::Serialization(format!("Failed to parse JSON from {path}: {e}"))
        })
    }

    async fn request_void(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout_ms: Option<u64>,
    ) -> Result<(), JellyfinError> {
        let _ = self
            .request_text(method, path, body, timeout_ms, None, false)
            .await?;
        Ok(())
    }

    async fn request_text(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout_ms: Option<u64>,
        base_url_override: Option<&str>,
        skip_unauthorized_handler: bool,
    ) -> Result<String, JellyfinError> {
        let base = self.require_base_url(base_url_override)?;
        let normalized_path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        let url = format!("{base}{normalized_path}");

        let (token, unauthorized_handler, network_error_handler) = {
            let st = self.state.read();
            (
                st.access_token.clone(),
                st.unauthorized_handler.clone(),
                st.network_error_handler.clone(),
            )
        };

        let auth_header = self.build_authorization_header_with_token(token.as_deref());
        let retryable = is_retryable_request(&method, &normalized_path);
        let max_retries = if retryable {
            NETWORK_RETRY_DELAYS_MS.len()
        } else {
            0
        };
        let req_timeout = Duration::from_millis(timeout_ms.unwrap_or(self.default_timeout_ms));

        for attempt in 0..=max_retries {
            let mut req = self
                .http
                .request(method.clone(), &url)
                .header(header::ACCEPT, "application/json")
                .header(header::AUTHORIZATION, &auth_header)
                .header("X-Emby-Authorization", &auth_header)
                .timeout(req_timeout);

            if let Some(tok) = &token {
                req = req.header("X-Emby-Token", tok);
            }

            if let Some(payload) = body {
                req = req.json(payload);
            }

            debug!(method = %method, url = %url, attempt = attempt + 1, "Jellyfin HTTP request");

            let response = match req.send().await {
                Ok(resp) => resp,
                Err(e) => {
                    let chain = format_error_chain(&e);
                    let is_transport =
                        e.is_connect() || e.is_request() || e.is_timeout() || e.is_body();
                    if is_transport && attempt < max_retries {
                        let delay_ms = NETWORK_RETRY_DELAYS_MS[attempt];
                        warn!(
                            url = %url,
                            attempt = attempt + 1,
                            delay_ms = delay_ms,
                            error = %chain,
                            "Jellyfin transient network error, retrying"
                        );
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    warn!(
                        url = %url,
                        attempts = attempt + 1,
                        error = %chain,
                        "Jellyfin network error"
                    );
                    if let Some(handler) = &network_error_handler {
                        handler(&url, &chain, None);
                    }
                    return Err(JellyfinError::Network(chain));
                }
            };

            let status = response.status();
            if !status.is_success() {
                let status_text = status.canonical_reason().unwrap_or("").to_string();
                let err_body = response.text().await.unwrap_or_default();
                let err =
                    JellyfinError::from_http_status(status.as_u16(), status_text, url.clone(), err_body);
                if status.is_server_error() {
                    let msg = err.to_string();
                    warn!(url = %url, status = status.as_u16(), error = %msg, "Jellyfin server error");
                    if let Some(handler) = &network_error_handler {
                        handler(&url, &msg, Some(status.as_u16()));
                    }
                }
                if status == StatusCode::UNAUTHORIZED && !skip_unauthorized_handler {
                    if let Some(handler) = unauthorized_handler {
                        handler(&err);
                    }
                }
                return Err(err);
            }

            match response.text().await {
                Ok(text) => return Ok(text),
                Err(e) => {
                    let chain = format_error_chain(&e);
                    let is_transport =
                        e.is_connect() || e.is_request() || e.is_timeout() || e.is_body();
                    if is_transport && attempt < max_retries {
                        let delay_ms = NETWORK_RETRY_DELAYS_MS[attempt];
                        warn!(
                            url = %url,
                            attempt = attempt + 1,
                            delay_ms = delay_ms,
                            error = %chain,
                            "Jellyfin body read error, retrying"
                        );
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    warn!(
                        url = %url,
                        attempts = attempt + 1,
                        error = %chain,
                        "Failed reading Jellyfin response body"
                    );
                    if let Some(handler) = &network_error_handler {
                        handler(&url, &chain, Some(status.as_u16()));
                    }
                    return Err(JellyfinError::Network(format!(
                        "Failed reading response body: {chain}"
                    )));
                }
            }
        }

        Err(JellyfinError::Network(format!(
            "Jellyfin request exhausted retries for {url}"
        )))
    }

    // --- System & Authentication ---

    pub async fn get_public_system_info(
        &self,
        base_url_override: Option<&str>,
    ) -> Result<JellyfinSystemInfo, JellyfinError> {
        self.request_json(
            Method::GET,
            "/System/Info/Public",
            None,
            None,
            base_url_override,
            true,
        )
        .await
    }

    pub async fn get_current_user(&self) -> Result<JellyfinUserDto, JellyfinError> {
        self.request_json(Method::GET, "/Users/Me", None, None, None, false)
            .await
    }

    pub async fn authenticate_by_name(
        &self,
        username: &str,
        password: &str,
    ) -> Result<AuthResult, JellyfinError> {
        let body = json!({
            "Username": username,
            "Pw": password,
        });
        let result: AuthResult = self
            .request_json(
                Method::POST,
                "/Users/AuthenticateByName",
                Some(&body),
                None,
                None,
                true,
            )
            .await?;

        self.set_auth(
            Some(result.access_token.clone()),
            Some(result.user.id.clone()),
        );
        Ok(result)
    }

    pub async fn is_quick_connect_enabled(&self) -> Result<bool, JellyfinError> {
        self.request_json(
            Method::GET,
            "/QuickConnect/Enabled",
            None,
            None,
            None,
            false,
        )
        .await
    }

    pub async fn initiate_quick_connect(&self) -> Result<QuickConnectResult, JellyfinError> {
        self.request_json(
            Method::POST,
            "/QuickConnect/Initiate",
            None,
            None,
            None,
            false,
        )
        .await
    }

    pub async fn get_quick_connect_state(
        &self,
        secret: &str,
    ) -> Result<QuickConnectResult, JellyfinError> {
        let query = build_query_string(&[("secret", Some(secret))]);
        self.request_json(
            Method::GET,
            &format!("/QuickConnect/Connect{query}"),
            None,
            None,
            None,
            false,
        )
        .await
    }

    pub async fn authenticate_with_quick_connect(
        &self,
        secret: &str,
    ) -> Result<AuthResult, JellyfinError> {
        let body = json!({ "Secret": secret });
        let result: AuthResult = self
            .request_json(
                Method::POST,
                "/Users/AuthenticateWithQuickConnect",
                Some(&body),
                None,
                None,
                true,
            )
            .await?;
        self.set_auth(
            Some(result.access_token.clone()),
            Some(result.user.id.clone()),
        );
        Ok(result)
    }

    pub async fn post_capabilities(
        &self,
        playable_media_types: Option<&[&str]>,
        supported_commands: Option<&[&str]>,
        supports_media_control: Option<bool>,
    ) -> Result<(), JellyfinError> {
        if self.access_token().is_none() {
            return Ok(());
        }
        let media_types = playable_media_types.unwrap_or(&["Video"]);
        let commands = supported_commands.unwrap_or(&[
            "VolumeUp",
            "VolumeDown",
            "ToggleMute",
            "SetAudioStreamIndex",
            "SetSubtitleStreamIndex",
            "Mute",
            "Unmute",
            "SetVolume",
            "DisplayMessage",
            "Play",
            "PlayState",
            "PlayNext",
            "PlayMediaSource",
        ]);
        let body = json!({
            "PlayableMediaTypes": media_types,
            "SupportedCommands": commands,
            "SupportsMediaControl": supports_media_control.unwrap_or(true),
        });
        self.request_void(Method::POST, "/Sessions/Capabilities/Full", Some(&body), None)
            .await
    }

    // --- Library & Discovery ---

    pub async fn get_views(
        &self,
        user_id_override: Option<&str>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Users/{}/Views", encode_path_segment(&user_id)),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn get_resume_items(
        &self,
        user_id_override: Option<&str>,
        limit: Option<u32>,
        include_item_types: Option<&[String]>,
        fields: Option<&[String]>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let limit_s = limit.unwrap_or(12).to_string();
        let types_s = include_item_types
            .map(|t| t.join(","))
            .unwrap_or_else(|| "Movie,Episode".to_string());
        let fields_s = fields
            .map(|f| f.join(","))
            .unwrap_or_else(|| "ProviderIds,Overview".to_string());
        let query = build_query_string(&[
            ("Limit", Some(limit_s.as_str())),
            ("IncludeItemTypes", Some(types_s.as_str())),
            ("Fields", Some(fields_s.as_str())),
        ]);
        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Users/{}/Items/Resume{query}", encode_path_segment(&user_id)),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn get_next_up(
        &self,
        user_id_override: Option<&str>,
        series_id: Option<&str>,
        limit: Option<u32>,
        enable_resumable: Option<bool>,
        fields: Option<&[String]>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let limit_s = limit.unwrap_or(24).to_string();
        let resumable_s = enable_resumable.unwrap_or(false).to_string();
        let fields_s = fields
            .map(|f| f.join(","))
            .unwrap_or_else(|| "ProviderIds,Overview".to_string());
        let query = build_query_string(&[
            ("UserId", Some(user_id.as_str())),
            ("SeriesId", series_id),
            ("Limit", Some(limit_s.as_str())),
            ("EnableResumable", Some(resumable_s.as_str())),
            ("Fields", Some(fields_s.as_str())),
        ]);
        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Shows/NextUp{query}"),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn get_latest_media(
        &self,
        parent_id: Option<&str>,
        user_id_override: Option<&str>,
        limit: Option<u32>,
        fields: Option<&[String]>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let limit_s = limit.unwrap_or(DEFAULT_LATEST_LIMIT).to_string();
        let fields_s = fields
            .map(|f| f.join(","))
            .unwrap_or_else(|| "ProviderIds,Overview".to_string());
        let query = build_query_string(&[
            ("ParentId", parent_id),
            ("Limit", Some(limit_s.as_str())),
            ("Fields", Some(fields_s.as_str())),
        ]);
        self.request_json(
            Method::GET,
            &format!("/Users/{}/Items/Latest{query}", encode_path_segment(&user_id)),
            None,
            None,
            None,
            false,
        )
        .await
    }

    pub async fn get_genres(
        &self,
        user_id_override: Option<&str>,
        parent_id: Option<&str>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let query = build_query_string(&[
            ("UserId", Some(user_id.as_str())),
            ("ParentId", parent_id),
        ]);
        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Genres{query}"),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn get_studios(
        &self,
        user_id_override: Option<&str>,
        parent_id: Option<&str>,
        start_index: Option<u32>,
        limit: Option<u32>,
        max_pages: Option<u32>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;

        if start_index.is_some() || limit.is_some() {
            let start_s = start_index.map(|v| v.to_string());
            let limit_s = limit.map(|v| v.to_string());
            let query = build_query_string(&[
                ("UserId", Some(user_id.as_str())),
                ("ParentId", parent_id),
                ("StartIndex", start_s.as_deref()),
                ("Limit", limit_s.as_deref()),
                ("EnableTotalRecordCount", Some("true")),
            ]);
            let res: ItemsQueryResult<BaseItemDto> = self
                .request_json(
                    Method::GET,
                    &format!("/Studios{query}"),
                    None,
                    None,
                    None,
                    false,
                )
                .await?;
            return Ok(res.items);
        }

        let max_p = max_pages.unwrap_or(STUDIOS_MAX_PAGES).max(1);
        let page_size_s = STUDIOS_DEFAULT_PAGE_SIZE.to_string();
        let mut collected = Vec::new();
        let mut current_start = 0u64;

        for _ in 0..max_p {
            let start_s = current_start.to_string();
            let query = build_query_string(&[
                ("UserId", Some(user_id.as_str())),
                ("ParentId", parent_id),
                ("StartIndex", Some(start_s.as_str())),
                ("Limit", Some(page_size_s.as_str())),
                ("EnableTotalRecordCount", Some("true")),
            ]);
            let res: ItemsQueryResult<BaseItemDto> = self
                .request_json(
                    Method::GET,
                    &format!("/Studios{query}"),
                    None,
                    None,
                    None,
                    false,
                )
                .await?;
            let count = res.items.len();
            if count == 0 {
                break;
            }
            collected.extend(res.items);
            current_start += count as u64;
            if let Some(total) = res.total_record_count {
                if collected.len() as u64 >= total {
                    break;
                }
            } else if count < STUDIOS_DEFAULT_PAGE_SIZE as usize {
                break;
            }
        }

        Ok(collected)
    }

    pub async fn get_suggestions(
        &self,
        user_id_override: Option<&str>,
        limit: Option<u32>,
        item_types: Option<&[String]>,
        fields: Option<&[String]>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let limit_s = limit.unwrap_or(12).to_string();
        let types_s = item_types
            .map(|t| t.join(","))
            .unwrap_or_else(|| "Movie,Series".to_string());
        let fields_s = fields
            .map(|f| f.join(","))
            .unwrap_or_else(|| "ProviderIds,Overview".to_string());
        let query = build_query_string(&[
            ("Limit", Some(limit_s.as_str())),
            ("Type", Some(types_s.as_str())),
            ("Fields", Some(fields_s.as_str())),
        ]);
        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Users/{}/Suggestions{query}", encode_path_segment(&user_id)),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn get_favorite_items(
        &self,
        user_id_override: Option<&str>,
        limit: Option<u32>,
        include_item_types: Option<&[String]>,
        fields: Option<&[String]>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        self.get_items_by_filter(ItemsFilterOptions {
            user_id: user_id_override.map(str::to_string),
            filters: Some(vec!["IsFavorite".to_string()]),
            include_item_types: Some(
                include_item_types
                    .map(|t| t.to_vec())
                    .unwrap_or_else(|| vec!["Movie".into(), "Series".into(), "Episode".into()]),
            ),
            recursive: Some(true),
            limit: Some(limit.unwrap_or(50)),
            fields: Some(
                fields
                    .map(|f| f.to_vec())
                    .unwrap_or_else(|| vec!["ProviderIds".into(), "Overview".into()]),
            ),
            ..Default::default()
        })
        .await
    }

    pub async fn get_person(
        &self,
        person_id: &str,
        user_id_override: Option<&str>,
    ) -> Result<BaseItemDto, JellyfinError> {
        self.get_item(person_id, user_id_override).await
    }

    pub async fn get_person_items(
        &self,
        person_ids: &[String],
        mut options: ItemsFilterOptions,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        options.person_ids = Some(person_ids.to_vec());
        if options.recursive.is_none() {
            options.recursive = Some(true);
        }
        if options.include_item_types.is_none() {
            options.include_item_types = Some(vec!["Movie".into(), "Series".into()]);
        }
        if options.fields.is_none() {
            options.fields = Some(vec!["ProviderIds".into(), "Overview".into()]);
        }
        self.get_items_by_filter(options).await
    }

    pub async fn search_items(
        &self,
        query_term: &str,
        mut options: ItemsFilterOptions,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        options.search_term = Some(query_term.to_string());
        if options.recursive.is_none() {
            options.recursive = Some(true);
        }
        if options.include_item_types.is_none() {
            options.include_item_types = Some(vec!["Movie".into(), "Series".into()]);
        }
        if options.fields.is_none() {
            options.fields = Some(vec!["ProviderIds".into()]);
        }
        self.get_items_by_filter(options).await
    }

    pub async fn get_items_by_filter(
        &self,
        filter: ItemsFilterOptions,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(filter.user_id.as_deref())?;
        let mut fields = filter.fields.unwrap_or_default();
        if !fields.iter().any(|f| f == "ProviderIds") {
            fields.push("ProviderIds".to_string());
        }

        let include_types = join_opt(&filter.include_item_types);
        let exclude_types = join_opt(&filter.exclude_item_types);
        let recursive_s = filter.recursive.map(|b| b.to_string());
        let genres = join_opt(&filter.genres);
        let studios = join_opt(&filter.studios);
        let studio_ids = join_opt(&filter.studio_ids);
        let tags = join_opt(&filter.tags);
        let filters = join_opt(&filter.filters);
        let sort_by = join_opt(&filter.sort_by);
        let sort_order = join_opt(&filter.sort_order);
        let start_s = filter.start_index.map(|v| v.to_string());
        let limit_s = filter.limit.map(|v| v.to_string());
        let ids = join_opt(&filter.ids);
        let fields_s = fields.join(",");
        let person_ids = join_opt(&filter.person_ids);

        let query = build_query_string(&[
            ("ParentId", filter.parent_id.as_deref()),
            ("IncludeItemTypes", include_types.as_deref()),
            ("ExcludeItemTypes", exclude_types.as_deref()),
            ("Recursive", recursive_s.as_deref()),
            ("Genres", genres.as_deref()),
            ("Studios", studios.as_deref()),
            ("StudioIds", studio_ids.as_deref()),
            ("Tags", tags.as_deref()),
            ("Filters", filters.as_deref()),
            ("SortBy", sort_by.as_deref()),
            ("SortOrder", sort_order.as_deref()),
            ("StartIndex", start_s.as_deref()),
            ("Limit", limit_s.as_deref()),
            ("Ids", ids.as_deref()),
            ("Fields", Some(fields_s.as_str())),
            ("PersonIds", person_ids.as_deref()),
            ("SearchTerm", filter.search_term.as_deref()),
            ("MaxPremiereDate", filter.max_premiere_date.as_deref()),
            ("MinPremiereDate", filter.min_premiere_date.as_deref()),
        ]);

        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Users/{}/Items{query}", encode_path_segment(&user_id)),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn get_query_filters(
        &self,
        parent_id: Option<&str>,
    ) -> Result<QueryFiltersDto, JellyfinError> {
        let user_id = self.user_id();
        let query = build_query_string(&[
            ("UserId", user_id.as_deref()),
            ("ParentId", parent_id),
        ]);
        match self
            .request_json(
                Method::GET,
                &format!("/Items/Filters{query}"),
                None,
                None,
                None,
                false,
            )
            .await
        {
            Ok(val) => Ok(val),
            Err(_) => {
                self.request_json(
                    Method::GET,
                    &format!("/Items/Filters/Legacy{query}"),
                    None,
                    None,
                    None,
                    false,
                )
                .await
            }
        }
    }

    pub async fn get_item(
        &self,
        item_id: &str,
        user_id_override: Option<&str>,
    ) -> Result<BaseItemDto, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        self.request_json(
            Method::GET,
            &format!(
                "/Users/{}/Items/{}",
                encode_path_segment(&user_id),
                encode_path_segment(item_id)
            ),
            None,
            None,
            None,
            false,
        )
        .await
    }

    pub async fn get_seasons(
        &self,
        series_id: &str,
        user_id_override: Option<&str>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let query = build_query_string(&[("UserId", Some(user_id.as_str()))]);
        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Shows/{}/Seasons{query}", encode_path_segment(series_id)),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn get_episodes(
        &self,
        series_id: &str,
        season_id: Option<&str>,
        user_id_override: Option<&str>,
        fields: Option<&[String]>,
        start_item_id: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let fields_s = fields
            .map(|f| f.join(","))
            .unwrap_or_else(|| "Overview,MediaSources".to_string());
        let limit_s = limit.map(|v| v.to_string());
        let query = build_query_string(&[
            ("UserId", Some(user_id.as_str())),
            ("SeasonId", season_id),
            ("Fields", Some(fields_s.as_str())),
            ("StartItemId", start_item_id),
            ("Limit", limit_s.as_deref()),
        ]);
        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Shows/{}/Episodes{query}", encode_path_segment(series_id)),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn get_similar_items(
        &self,
        item_id: &str,
        limit: Option<u32>,
        user_id_override: Option<&str>,
    ) -> Result<Vec<BaseItemDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let limit_s = limit.unwrap_or(12).to_string();
        let query = build_query_string(&[
            ("UserId", Some(user_id.as_str())),
            ("Limit", Some(limit_s.as_str())),
        ]);
        let res: ItemsQueryResult<BaseItemDto> = self
            .request_json(
                Method::GET,
                &format!("/Items/{}/Similar{query}", encode_path_segment(item_id)),
                None,
                None,
                None,
                false,
            )
            .await?;
        Ok(res.items)
    }

    pub async fn mark_played(
        &self,
        item_id: &str,
        played: bool,
        user_id_override: Option<&str>,
    ) -> Result<(), JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let method = if played { Method::POST } else { Method::DELETE };
        self.request_void(
            method,
            &format!(
                "/Users/{}/PlayedItems/{}",
                encode_path_segment(&user_id),
                encode_path_segment(item_id)
            ),
            None,
            None,
        )
        .await
    }

    pub async fn set_favorite(
        &self,
        item_id: &str,
        favorite: bool,
        user_id_override: Option<&str>,
    ) -> Result<(), JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let method = if favorite {
            Method::POST
        } else {
            Method::DELETE
        };
        self.request_void(
            method,
            &format!(
                "/Users/{}/FavoriteItems/{}",
                encode_path_segment(&user_id),
                encode_path_segment(item_id)
            ),
            None,
            None,
        )
        .await
    }

    // --- Live TV & EPG ---

    pub async fn get_live_tv_channel(
        &self,
        channel_id: &str,
        user_id_override: Option<&str>,
    ) -> Result<LiveTvChannelDto, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let query = build_query_string(&[("UserId", Some(user_id.as_str()))]);
        self.request_json(
            Method::GET,
            &format!(
                "/LiveTv/Channels/{}{query}",
                encode_path_segment(channel_id)
            ),
            None,
            None,
            None,
            false,
        )
        .await
    }

    pub async fn get_live_tv_channels(
        &self,
        user_id_override: Option<&str>,
        fields: Option<&[String]>,
        sort: bool,
    ) -> Result<Vec<LiveTvChannelDto>, JellyfinError> {
        let user_id = self.require_user_id(user_id_override)?;
        let fields_s = fields
            .map(|f| f.join(","))
            .unwrap_or_else(|| "Tags,Genres,Overview".to_string());
        let query = build_query_string(&[
            ("UserId", Some(user_id.as_str())),
            ("AddCurrentProgram", Some("true")),
            ("EnableUserData", Some("true")),
            ("EnableImages", Some("true")),
            ("Fields", Some(fields_s.as_str())),
        ]);
        let res: ItemsQueryResult<LiveTvChannelDto> = self
            .request_json(
                Method::GET,
                &format!("/LiveTv/Channels{query}"),
                None,
                None,
                None,
                false,
            )
            .await?;

        let mut items = res.items;
        if sort {
            items.sort_by(|a, b| {
                let a_fav = a
                    .pointer("/UserData/IsFavorite")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let b_fav = b
                    .pointer("/UserData/IsFavorite")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if a_fav != b_fav {
                    return b_fav.cmp(&a_fav);
                }

                let a_num = parse_channel_number(a.get("ChannelNumber").and_then(Value::as_str));
                let b_num = parse_channel_number(b.get("ChannelNumber").and_then(Value::as_str));
                if a_num != b_num {
                    return a_num.total_cmp(&b_num);
                }

                let a_name = a
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase();
                let b_name = b
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase();
                a_name.cmp(&b_name)
            });
        }
        Ok(items)
    }

    pub async fn get_live_tv_programs(
        &self,
        options: GetLiveTvProgramsOptions,
    ) -> Result<Vec<LiveTvProgramDto>, JellyfinError> {
        let user_id = self.require_user_id(options.user_id.as_deref())?;
        let now = Utc::now();
        let window_hours = options.window_hours.unwrap_or(DEFAULT_EPG_WINDOW_HOURS);
        let min_end_iso = options
            .min_end_date
            .unwrap_or_else(|| now.to_rfc3339());
        let max_start_iso = options
            .max_start_date
            .unwrap_or_else(|| (now + ChronoDuration::hours(window_hours)).to_rfc3339());
        let fields_s = options
            .fields
            .map(|f| f.join(","))
            .unwrap_or_else(|| "Overview".to_string());
        let limit_s = options.limit.map(|v| v.to_string());

        let fetch_chunk = |channel_ids: Option<String>| {
            let user_id = user_id.clone();
            let min_end_iso = min_end_iso.clone();
            let max_start_iso = max_start_iso.clone();
            let fields_s = fields_s.clone();
            let limit_s = limit_s.clone();
            async move {
                let query = build_query_string(&[
                    ("UserId", Some(user_id.as_str())),
                    ("ChannelIds", channel_ids.as_deref()),
                    ("HasAired", Some("false")),
                    ("MinEndDate", Some(min_end_iso.as_str())),
                    ("MaxStartDate", Some(max_start_iso.as_str())),
                    ("Limit", limit_s.as_deref()),
                    ("EnableImages", Some("false")),
                    ("EnableUserData", Some("false")),
                    ("Fields", Some(fields_s.as_str())),
                ]);
                let res: ItemsQueryResult<LiveTvProgramDto> = self
                    .request_json(
                        Method::GET,
                        &format!("/LiveTv/Programs{query}"),
                        None,
                        None,
                        None,
                        false,
                    )
                    .await?;
                Ok::<Vec<LiveTvProgramDto>, JellyfinError>(res.items)
            }
        };

        match options.channel_ids {
            Some(ids) if !ids.is_empty() => {
                let mut all = Vec::new();
                for chunk in ids.chunks(LIVE_TV_PROGRAM_CHUNK_SIZE) {
                    let chunk_s = chunk.join(",");
                    all.extend(fetch_chunk(Some(chunk_s)).await?);
                }
                Ok(all)
            }
            _ => fetch_chunk(None).await,
        }
    }

    pub async fn close_live_stream(&self, live_stream_id: &str) -> Result<(), JellyfinError> {
        let query = build_query_string(&[("liveStreamId", Some(live_stream_id))]);
        self.request_void(
            Method::POST,
            &format!("/LiveStreams/Close{query}"),
            None,
            None,
        )
        .await
    }

    // --- Playback & Media URLs ---

    pub async fn get_playback_info(
        &self,
        item_id: &str,
        options: GetPlaybackInfoOptions,
    ) -> Result<PlaybackInfoResponse, JellyfinError> {
        let user_id = self.require_user_id(options.user_id.as_deref())?;
        let profile = options
            .device_profile
            .unwrap_or_else(build_desktop_mpv_device_profile);

        let max_bitrate = options
            .max_streaming_bitrate
            .or_else(|| profile.get("MaxStreamingBitrate").and_then(Value::as_u64));

        let mut payload = serde_json::Map::new();
        payload.insert("UserId".into(), json!(user_id));
        if let Some(v) = max_bitrate {
            payload.insert("MaxStreamingBitrate".into(), json!(v));
        }
        if let Some(v) = options.start_time_ticks {
            payload.insert("StartTimeTicks".into(), json!(v));
        }
        if let Some(v) = options.audio_stream_index {
            payload.insert("AudioStreamIndex".into(), json!(v));
        }
        if let Some(v) = options.subtitle_stream_index {
            payload.insert("SubtitleStreamIndex".into(), json!(v));
        }
        if let Some(v) = options.media_source_id {
            payload.insert("MediaSourceId".into(), json!(v));
        }
        if let Some(v) = options.live_stream_id {
            payload.insert("LiveStreamId".into(), json!(v));
        }
        payload.insert(
            "EnableDirectPlay".into(),
            json!(options.enable_direct_play.unwrap_or(true)),
        );
        payload.insert(
            "EnableDirectStream".into(),
            json!(options.enable_direct_stream.unwrap_or(true)),
        );
        payload.insert(
            "EnableTranscoding".into(),
            json!(options.enable_transcoding.unwrap_or(true)),
        );
        payload.insert(
            "AllowVideoStreamCopy".into(),
            json!(options.allow_video_stream_copy.unwrap_or(true)),
        );
        payload.insert(
            "AllowAudioStreamCopy".into(),
            json!(options.allow_audio_stream_copy.unwrap_or(true)),
        );
        payload.insert(
            "AutoOpenLiveStream".into(),
            json!(options.auto_open_live_stream.unwrap_or(true)),
        );
        payload.insert("DeviceProfile".into(), profile);

        self.request_json(
            Method::POST,
            &format!("/Items/{}/PlaybackInfo", encode_path_segment(item_id)),
            Some(&Value::Object(payload)),
            None,
            None,
            false,
        )
        .await
    }

    pub async fn report_playback_start(
        &self,
        mut info: PlaybackStartInfoDto,
    ) -> Result<(), JellyfinError> {
        if info.can_seek.is_none() {
            info.can_seek = Some(true);
        }
        if info.is_paused.is_none() {
            info.is_paused = Some(false);
        }
        if info.is_muted.is_none() {
            info.is_muted = Some(false);
        }
        if info.play_method.is_none() {
            info.play_method = Some("DirectPlay".to_string());
        }
        if info.repeat_mode.is_none() {
            info.repeat_mode = Some("RepeatNone".to_string());
        }
        if info.playback_order.is_none() {
            info.playback_order = Some("Default".to_string());
        }
        let body = to_json_value(&info)?;
        self.request_void(Method::POST, "/Sessions/Playing", Some(&body), None)
            .await
    }

    pub async fn report_playback_progress(
        &self,
        mut info: PlaybackProgressInfoDto,
    ) -> Result<(), JellyfinError> {
        if info.can_seek.is_none() {
            info.can_seek = Some(true);
        }
        if info.is_paused.is_none() {
            info.is_paused = Some(false);
        }
        if info.is_muted.is_none() {
            info.is_muted = Some(false);
        }
        if info.play_method.is_none() {
            info.play_method = Some("DirectPlay".to_string());
        }
        if info.repeat_mode.is_none() {
            info.repeat_mode = Some("RepeatNone".to_string());
        }
        if info.playback_order.is_none() {
            info.playback_order = Some("Default".to_string());
        }
        let body = to_json_value(&info)?;
        self.request_void(Method::POST, "/Sessions/Playing/Progress", Some(&body), None)
            .await
    }

    pub async fn report_playback_stopped(
        &self,
        mut info: PlaybackStopInfoDto,
    ) -> Result<(), JellyfinError> {
        if info.failed.is_none() {
            info.failed = Some(false);
        }
        let body = to_json_value(&info)?;
        self.request_void(Method::POST, "/Sessions/Playing/Stopped", Some(&body), None)
            .await
    }

    pub fn get_direct_stream_url(
        &self,
        item_id: &str,
        media_source_id: &str,
        options: DirectStreamUrlOptions,
    ) -> Result<String, JellyfinError> {
        let base = self.require_base_url(None)?;
        let token = self.access_token();
        let query = build_query_string(&[
            ("Static", Some("true")),
            ("MediaSourceId", Some(media_source_id)),
            ("Container", options.container.as_deref()),
            ("PlaySessionId", options.play_session_id.as_deref()),
            ("LiveStreamId", options.live_stream_id.as_deref()),
            ("Tag", options.tag.as_deref()),
            ("api_key", token.as_deref()),
        ]);
        Ok(format!(
            "{base}/Videos/{}/stream{query}",
            encode_path_segment(item_id)
        ))
    }

    pub fn get_image_url(
        &self,
        item_id: &str,
        options: ImageUrlOptions,
    ) -> Result<String, JellyfinError> {
        let base = self.require_base_url(None)?;
        let image_type = options.image_type.as_deref().unwrap_or("Primary");
        let max_width = options.max_width.or(options.fill_width).unwrap_or(420);
        let quality = options.quality.unwrap_or(90);
        let max_width_s = max_width.to_string();
        let fill_height_s = options.fill_height.map(|v| v.to_string());
        let quality_s = quality.to_string();

        let query = build_query_string(&[
            ("maxWidth", Some(max_width_s.as_str())),
            ("fillHeight", fill_height_s.as_deref()),
            ("quality", Some(quality_s.as_str())),
            ("format", options.format.as_deref()),
            ("tag", options.tag.as_deref()),
        ]);

        let image_path = if image_type == "Backdrop" {
            "Backdrop/0".to_string()
        } else {
            encode_path_segment(image_type)
        };

        Ok(format!(
            "{base}/Items/{}/Images/{image_path}{query}",
            encode_path_segment(item_id)
        ))
    }

    // --- Segments (Official API & IntroSkipper Plugin) ---

    pub async fn get_media_segments(&self, item_id: &str) -> Vec<MediaSegment> {
        let res: Result<ItemsQueryResult<MediaSegmentDto>, JellyfinError> = self
            .request_json(
                Method::GET,
                &format!("/MediaSegments/{}", encode_path_segment(item_id)),
                None,
                None,
                None,
                false,
            )
            .await;

        let Ok(payload) = res else {
            return Vec::new();
        };

        let mut segments = Vec::new();
        for dto in payload.items {
            let (Some(start_ticks), Some(end_ticks)) = (dto.start_ticks, dto.end_ticks) else {
                continue;
            };
            let start_ms = (start_ticks as f64 / TICKS_PER_MS).round() as i64;
            let end_ms = (end_ticks as f64 / TICKS_PER_MS).round() as i64;
            if end_ms > start_ms {
                segments.push(MediaSegment {
                    r#type: SegmentType::from_raw(dto.r#type.as_deref()),
                    start_ms,
                    end_ms,
                    source: SegmentSource::Official,
                });
            }
        }
        segments
    }

    pub async fn get_intro_skipper_timestamps(&self, item_id: &str) -> Vec<MediaSegment> {
        let res: Result<Value, JellyfinError> = self
            .request_json(
                Method::GET,
                &format!("/Episode/{}/IntroTimestamps", encode_path_segment(item_id)),
                None,
                Some(INTRO_SKIPPER_TIMEOUT_MS),
                None,
                false,
            )
            .await;

        let Ok(payload) = res else {
            return Vec::new();
        };

        let mut segments = Vec::new();
        push_intro_skipper_segment(
            &mut segments,
            payload.get("Introduction"),
            SegmentType::Intro,
        );
        push_intro_skipper_segment(&mut segments, payload.get("Credits"), SegmentType::Outro);
        segments
    }

    // --- SyncPlay ---

    pub async fn syncplay_list_groups(&self) -> Vec<SyncPlayGroupInfo> {
        self.request_json::<Vec<SyncPlayGroupInfo>>(
            Method::GET,
            "/SyncPlay/List",
            None,
            None,
            None,
            false,
        )
        .await
        .unwrap_or_default()
    }

    pub async fn syncplay_create_group(&self, group_name: &str) -> Result<(), JellyfinError> {
        let body = json!({ "GroupName": group_name });
        self.request_void(Method::POST, "/SyncPlay/New", Some(&body), None)
            .await
    }

    pub async fn syncplay_join_group(&self, group_id: &str) -> Result<(), JellyfinError> {
        let body = json!({ "GroupId": group_id });
        self.request_void(Method::POST, "/SyncPlay/Join", Some(&body), None)
            .await
    }

    pub async fn syncplay_leave_group(&self) -> Result<(), JellyfinError> {
        self.request_void(Method::POST, "/SyncPlay/Leave", None, None)
            .await
    }

    pub async fn syncplay_send_command(
        &self,
        command: SyncPlayCommand,
    ) -> Result<(), JellyfinError> {
        match command.command {
            SyncPlayCommandType::Pause => {
                self.request_void(Method::POST, "/SyncPlay/Pause", None, None)
                    .await
            }
            SyncPlayCommandType::Unpause => {
                self.request_void(Method::POST, "/SyncPlay/Unpause", None, None)
                    .await
            }
            SyncPlayCommandType::Stop => {
                self.request_void(Method::POST, "/SyncPlay/Stop", None, None)
                    .await
            }
            SyncPlayCommandType::Seek => {
                let body = json!({
                    "PositionTicks": command.position_ticks.unwrap_or(0).max(0),
                });
                self.request_void(Method::POST, "/SyncPlay/Seek", Some(&body), None)
                    .await
            }
            SyncPlayCommandType::Buffering => {
                let mut body = json!({
                    "When": command.when.unwrap_or_else(|| Utc::now().to_rfc3339()),
                    "PositionTicks": command.position_ticks.unwrap_or(0).max(0),
                    "IsPlaying": false,
                });
                if let Some(pid) = command.playlist_item_id {
                    body["PlaylistItemId"] = json!(pid);
                }
                self.request_void(Method::POST, "/SyncPlay/Buffering", Some(&body), None)
                    .await
            }
            SyncPlayCommandType::Ready => {
                let mut body = json!({
                    "When": command.when.unwrap_or_else(|| Utc::now().to_rfc3339()),
                    "PositionTicks": command.position_ticks.unwrap_or(0).max(0),
                    "IsPlaying": true,
                });
                if let Some(pid) = command.playlist_item_id {
                    body["PlaylistItemId"] = json!(pid);
                }
                self.request_void(Method::POST, "/SyncPlay/Ready", Some(&body), None)
                    .await
            }
        }
    }
}

fn push_intro_skipper_segment(
    out: &mut Vec<MediaSegment>,
    obj: Option<&Value>,
    seg_type: SegmentType,
) {
    let Some(obj) = obj else { return };
    let (Some(start), Some(end)) = (
        obj.get("IntroStart").and_then(Value::as_f64),
        obj.get("IntroEnd").and_then(Value::as_f64),
    ) else {
        return;
    };
    if start.is_finite() && end.is_finite() && end > start {
        out.push(MediaSegment {
            r#type: seg_type,
            start_ms: (start * 1000.0).round() as i64,
            end_ms: (end * 1000.0).round() as i64,
            source: SegmentSource::IntroSkipper,
        });
    }
}

pub(crate) fn normalize_base_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

pub(crate) fn sanitize_header_value(value: &str) -> String {
    value
        .chars()
        .filter(|c| *c != '"' && *c != '\r' && *c != '\n')
        .collect::<String>()
        .trim()
        .to_string()
}

pub(crate) fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_upper((byte >> 4) & 0x0f));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'A' + (n - 10)) as char,
        _ => '0',
    }
}

fn build_query_string(params: &[(&str, Option<&str>)]) -> String {
    let mut ser = form_urlencoded::Serializer::new(String::new());
    let mut any = false;
    for (key, value) in params {
        if let Some(v) = value {
            any = true;
            ser.append_pair(key, v);
        }
    }
    if any {
        format!("?{}", ser.finish())
    } else {
        String::new()
    }
}

fn join_opt(values: &Option<Vec<String>>) -> Option<String> {
    values.as_ref().filter(|v| !v.is_empty()).map(|v| v.join(","))
}

fn parse_channel_number(raw: Option<&str>) -> f64 {
    raw.and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite())
        .unwrap_or(f64::MAX)
}

fn to_json_value<T: Serialize>(value: &T) -> Result<Value, JellyfinError> {
    serde_json::to_value(value).map_err(|e| JellyfinError::Serialization(e.to_string()))
}
