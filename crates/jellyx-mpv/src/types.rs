use serde::{Deserialize, Serialize};

/// Playback engine identifier matching `@jellyx/ui` `PlayerEngineKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlayerEngineKind {
    AvplayTizen,
    MseLiveTv,
    NativeVideo,
    #[default]
    LibmpvDesktop,
}

/// Playback lifecycle FSM states matching `@jellyx/ui` `PlayerLifecycleState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlayerLifecycleState {
    #[default]
    Idle,
    Loading,
    Buffering,
    Ready,
    Playing,
    Paused,
    Ended,
    Error,
}

/// Track kind matching `@jellyx/ui` `PlaybackTrackType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlaybackTrackType {
    Video,
    Audio,
    Subtitle,
}

/// Subtitle render preference matching `@jellyx/ui` `SubtitleRenderPreference`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleRenderPreference {
    #[default]
    Auto,
    VttLite,
}

/// Active subtitle renderer matching `@jellyx/ui` `ActiveSubtitleRenderMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ActiveSubtitleRenderMode {
    Jassub,
    VttLite,
    NativeText,
    #[default]
    Off,
}

/// Segment marker kind matching `@jellyx/ui` `PlaybackSegmentMarker['type']`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlaybackSegmentType {
    Intro,
    Outro,
}

/// Device RAM tier matching `@jellyx/ui` `PlayerTelemetry['ramTier']`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RamTier {
    Low,
    Medium,
    #[default]
    High,
}

/// Video scaling / zoom mode matching `PlayerController.setZoomMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VideoZoomMode {
    #[default]
    #[serde(rename = "contain")]
    Contain,
    #[serde(rename = "fill")]
    Fill,
    #[serde(rename = "zoom219")]
    Zoom219,
}

/// Media track metadata matching `@jellyx/ui` `PlaybackTrack`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackTrack {
    pub id: String,
    pub index: i64,
    #[serde(rename = "type")]
    pub track_type: PlaybackTrackType,
    pub label: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub is_default: Option<bool>,
    #[serde(default)]
    pub is_forced: Option<bool>,
    #[serde(default)]
    pub is_external: Option<bool>,
    #[serde(default)]
    pub channels: Option<u32>,
    #[serde(default)]
    pub bitrate: Option<u64>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub video_range_type: Option<String>,
    #[serde(default)]
    pub delivery_url: Option<String>,
}

/// Intro/outro segment marker matching `@jellyx/ui` `PlaybackSegmentMarker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackSegmentMarker {
    #[serde(rename = "type")]
    pub segment_type: PlaybackSegmentType,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Chapter marker matching `@jellyx/ui` `PlaybackChapterMarker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackChapterMarker {
    pub start_position_ms: u64,
    #[serde(default)]
    pub name: Option<String>,
}

/// External subtitle track metadata passed to `libmpv` via `sub-add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSubtitle {
    pub url: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub codec: Option<String>,
}

/// Playback load request matching `@jellyx/ui` `PlaybackRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackRequest {
    pub item_id: String,
    pub item_kind: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub media_source_id: Option<String>,
    pub source_url: String,
    #[serde(default)]
    pub live_stream_id: Option<String>,
    #[serde(default)]
    pub play_session_id: Option<String>,
    pub is_live_tv: bool,
    #[serde(default)]
    pub start_position_ms: Option<u64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub audio_track_index: Option<i64>,
    #[serde(default)]
    pub subtitle_track_index: Option<i64>,
    #[serde(default)]
    pub preferred_audio_language: Option<String>,
    #[serde(default)]
    pub preferred_subtitle_language: Option<String>,
    #[serde(default)]
    pub preferred_engine: Option<PlayerEngineKind>,
    #[serde(default)]
    pub subtitle_mode: Option<SubtitleRenderPreference>,
    #[serde(default)]
    pub series_id: Option<String>,
    #[serde(default)]
    pub season_id: Option<String>,
    #[serde(default)]
    pub next_episode_id: Option<String>,
    #[serde(default)]
    pub next_episode_title: Option<String>,
    #[serde(default)]
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub chapters: Vec<PlaybackChapterMarker>,
    #[serde(default)]
    pub segments: Vec<PlaybackSegmentMarker>,
    #[serde(default)]
    pub external_subtitles: Vec<ExternalSubtitle>,
    #[serde(default)]
    pub http_headers: Vec<String>,
}

/// Active subtitle cue matching `@jellyx/ui` `PlayerSubtitleCue`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerSubtitleCue {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default)]
    pub is_ass_overlay: Option<bool>,
}

/// Live TV EPG metadata matching `@jellyx/ui` `PlayerControllerSnapshot['liveChannelEpg']`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveChannelEpg {
    #[serde(default)]
    pub current_title: Option<String>,
    #[serde(default)]
    pub next_title: Option<String>,
    #[serde(default)]
    pub remaining_min: Option<u32>,
}

/// Runtime telemetry matching `@jellyx/ui` `PlayerTelemetry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerTelemetry {
    pub engine: PlayerEngineKind,
    pub codec_video: Option<String>,
    pub codec_audio: Option<String>,
    pub resolution: Option<String>,
    #[serde(default)]
    pub fps: Option<f64>,
    #[serde(default)]
    pub audio_channels: Option<u32>,
    #[serde(default)]
    pub container: Option<String>,
    pub video_bitrate_bps: Option<u64>,
    pub audio_bitrate_bps: Option<u64>,
    pub bandwidth_estimate_bps: Option<u64>,
    pub dropped_frames: u64,
    pub decoded_frames: u64,
    pub buffer_ahead_sec: f64,
    pub live_latency_sec: Option<f64>,
    pub is_direct_play: bool,
    pub subtitle_render_mode: ActiveSubtitleRenderMode,
    pub hdr_mode: Option<String>,
    pub ram_tier: RamTier,
    pub reconnect_count: u32,
}

impl Default for PlayerTelemetry {
    fn default() -> Self {
        Self {
            engine: PlayerEngineKind::LibmpvDesktop,
            codec_video: None,
            codec_audio: None,
            resolution: None,
            fps: None,
            audio_channels: None,
            container: None,
            video_bitrate_bps: None,
            audio_bitrate_bps: None,
            bandwidth_estimate_bps: None,
            dropped_frames: 0,
            decoded_frames: 0,
            buffer_ahead_sec: 0.0,
            live_latency_sec: None,
            is_direct_play: true,
            subtitle_render_mode: ActiveSubtitleRenderMode::Off,
            hdr_mode: None,
            ram_tier: RamTier::High,
            reconnect_count: 0,
        }
    }
}

/// Full player snapshot matching `@jellyx/ui` `PlayerControllerSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerControllerSnapshot {
    pub state: PlayerLifecycleState,
    pub is_playing: bool,
    pub is_buffering: bool,
    pub is_live_tv: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub buffered_ms: u64,
    pub volume: f64,
    pub is_muted: bool,
    pub playback_rate: f64,
    pub active_audio_track_index: Option<i64>,
    pub active_subtitle_track_index: Option<i64>,
    pub audio_tracks: Vec<PlaybackTrack>,
    pub subtitle_tracks: Vec<PlaybackTrack>,
    pub active_subtitle_cue: Option<PlayerSubtitleCue>,
    pub active_segment: Option<PlaybackSegmentMarker>,
    #[serde(default)]
    pub live_channel_epg: Option<LiveChannelEpg>,
    pub telemetry: PlayerTelemetry,
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_blocked_by_concurrent_limit: Option<bool>,
}

impl Default for PlayerControllerSnapshot {
    fn default() -> Self {
        Self {
            state: PlayerLifecycleState::Idle,
            is_playing: false,
            is_buffering: false,
            is_live_tv: false,
            position_ms: 0,
            duration_ms: 0,
            buffered_ms: 0,
            volume: 1.0,
            is_muted: false,
            playback_rate: 1.0,
            active_audio_track_index: None,
            active_subtitle_track_index: None,
            audio_tracks: Vec::new(),
            subtitle_tracks: Vec::new(),
            active_subtitle_cue: None,
            active_segment: None,
            live_channel_epg: None,
            telemetry: PlayerTelemetry::default(),
            error_message: None,
            is_blocked_by_concurrent_limit: Some(false),
        }
    }
}
