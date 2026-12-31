use std::sync::Arc;
use std::time::{Duration, Instant};

use jellyx_jellyfin::{
    JellyfinClient, PlaybackProgressInfoDto, PlaybackStartInfoDto, PlaybackStopInfoDto,
};
use jellyx_mpv::{PlaybackRequest, PlayerControllerSnapshot, PlayerLifecycleState};
use parking_lot::Mutex;
use tracing::warn;

/// Minimum interval between periodic playback progress reports to Jellyfin.
pub const PROGRESS_REPORT_INTERVAL: Duration = Duration::from_secs(10);

/// Convert milliseconds to Jellyfin ticks (10,000 ticks per millisecond).
pub fn ms_to_ticks(ms: u64) -> i64 {
    let ticks = ms.saturating_mul(10_000);
    ticks.min(i64::MAX as u64) as i64
}

#[derive(Debug, Clone)]
struct ActiveSession {
    item_id: String,
    media_source_id: Option<String>,
    play_session_id: Option<String>,
    live_stream_id: Option<String>,
    started_reported: bool,
    last_progress_at: Option<Instant>,
    last_paused: bool,
    last_muted: bool,
    last_audio_idx: Option<i64>,
    last_sub_idx: Option<i64>,
    last_position_ms: u64,
    is_live_tv: bool,
}

impl ActiveSession {
    fn from_request(req: &PlaybackRequest) -> Self {
        Self {
            item_id: req.item_id.clone(),
            media_source_id: req.media_source_id.clone(),
            play_session_id: req.play_session_id.clone(),
            live_stream_id: req.live_stream_id.clone(),
            started_reported: false,
            last_progress_at: None,
            last_paused: false,
            last_muted: false,
            last_audio_idx: req.audio_track_index,
            last_sub_idx: req.subtitle_track_index,
            last_position_ms: req.start_position_ms.unwrap_or(0),
            is_live_tv: req.is_live_tv,
        }
    }

    fn matches_request(&self, req: &PlaybackRequest) -> bool {
        self.item_id == req.item_id && self.play_session_id == req.play_session_id
    }

    fn build_stop_action(&self) -> Option<ReportAction> {
        let close_live_stream_id = if self.is_live_tv {
            self.live_stream_id.clone().filter(|s| !s.trim().is_empty())
        } else {
            None
        };

        if self.started_reported {
            Some(ReportAction::Stopped {
                info: PlaybackStopInfoDto {
                    item_id: self.item_id.clone(),
                    media_source_id: self.media_source_id.clone(),
                    play_session_id: self.play_session_id.clone(),
                    live_stream_id: self.live_stream_id.clone(),
                    position_ticks: Some(ms_to_ticks(self.last_position_ms)),
                    failed: Some(false),
                },
                close_live_stream_id,
            })
        } else {
            close_live_stream_id.map(ReportAction::CloseLiveStream)
        }
    }
}

/// Actions produced by the pure playback reporter state machine.
#[derive(Debug, Clone)]
pub enum ReportAction {
    Start(PlaybackStartInfoDto),
    Progress(PlaybackProgressInfoDto),
    Stopped {
        info: PlaybackStopInfoDto,
        close_live_stream_id: Option<String>,
    },
    CloseLiveStream(String),
}

/// Pure, synchronously testable state machine for automatic Jellyfin playback reporting.
#[derive(Default)]
pub struct PlaybackReporterState {
    active: Option<ActiveSession>,
}

impl PlaybackReporterState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Process a player snapshot and return zero or more Jellyfin reporting actions.
    pub fn on_snapshot(
        &mut self,
        snapshot: &PlayerControllerSnapshot,
        current_request: Option<&PlaybackRequest>,
        now: Instant,
    ) -> Vec<ReportAction> {
        let mut actions = Vec::new();

        // If the loaded request changed without an explicit stop, close out the previous session.
        if let Some(req) = current_request {
            if let Some(existing) = &self.active {
                if !existing.matches_request(req) {
                    if let Some(old) = self.active.take() {
                        if let Some(action) = old.build_stop_action() {
                            actions.push(action);
                        }
                    }
                }
            }
        }

        match snapshot.state {
            PlayerLifecycleState::Playing => {
                if self.active.is_none() {
                    if let Some(req) = current_request {
                        self.active = Some(ActiveSession::from_request(req));
                    } else {
                        return actions;
                    }
                }

                let session = self.active.as_mut().unwrap();
                session.last_position_ms = snapshot.position_ms;
                let volume_level =
                    Some((snapshot.volume * 100.0).round().clamp(0.0, 100.0) as u32);

                if !session.started_reported {
                    session.started_reported = true;
                    session.last_progress_at = Some(now);
                    session.last_paused = false;
                    session.last_muted = snapshot.is_muted;
                    session.last_audio_idx = snapshot.active_audio_track_index;
                    session.last_sub_idx = snapshot.active_subtitle_track_index;

                    actions.push(ReportAction::Start(PlaybackStartInfoDto {
                        item_id: session.item_id.clone(),
                        media_source_id: session.media_source_id.clone(),
                        play_session_id: session.play_session_id.clone(),
                        live_stream_id: session.live_stream_id.clone(),
                        can_seek: Some(!session.is_live_tv),
                        is_paused: Some(false),
                        is_muted: Some(snapshot.is_muted),
                        position_ticks: Some(ms_to_ticks(snapshot.position_ms)),
                        audio_stream_index: snapshot.active_audio_track_index.map(|i| i as i32),
                        subtitle_stream_index: snapshot
                            .active_subtitle_track_index
                            .map(|i| i as i32),
                        volume_level,
                        play_method: Some("DirectPlay".to_string()),
                        ..Default::default()
                    }));
                } else if should_report_progress(session, false, snapshot, now) {
                    session.last_progress_at = Some(now);
                    session.last_paused = false;
                    session.last_muted = snapshot.is_muted;
                    session.last_audio_idx = snapshot.active_audio_track_index;
                    session.last_sub_idx = snapshot.active_subtitle_track_index;

                    actions.push(build_progress_action(session, false, snapshot, volume_level));
                }
            }
            PlayerLifecycleState::Paused => {
                if let Some(session) = self.active.as_mut() {
                    session.last_position_ms = snapshot.position_ms;
                    if session.started_reported
                        && should_report_progress(session, true, snapshot, now)
                    {
                        let volume_level =
                            Some((snapshot.volume * 100.0).round().clamp(0.0, 100.0) as u32);
                        session.last_progress_at = Some(now);
                        session.last_paused = true;
                        session.last_muted = snapshot.is_muted;
                        session.last_audio_idx = snapshot.active_audio_track_index;
                        session.last_sub_idx = snapshot.active_subtitle_track_index;

                        actions.push(build_progress_action(session, true, snapshot, volume_level));
                    }
                }
            }
            PlayerLifecycleState::Ended => {
                if let Some(mut session) = self.active.take() {
                    if snapshot.position_ms > 0 {
                        session.last_position_ms = snapshot.position_ms;
                    }
                    if let Some(action) = session.build_stop_action() {
                        actions.push(action);
                    }
                }
            }
            PlayerLifecycleState::Loading | PlayerLifecycleState::Buffering | PlayerLifecycleState::Ready => {
                if let Some(session) = self.active.as_mut() {
                    if snapshot.position_ms > 0 {
                        session.last_position_ms = snapshot.position_ms;
                    }
                }
            }
            PlayerLifecycleState::Idle | PlayerLifecycleState::Error => {}
        }

        actions
    }

    /// Finish and clear the active session (e.g. on `mpv_stop`, `mpv_force_stop`, `mpv_dispose`).
    pub fn on_stop(&mut self, final_position_ms: Option<u64>) -> Vec<ReportAction> {
        let Some(mut session) = self.active.take() else {
            return Vec::new();
        };
        if let Some(pos) = final_position_ms {
            if pos > 0 {
                session.last_position_ms = pos;
            }
        }
        session.build_stop_action().into_iter().collect()
    }
}

fn should_report_progress(
    session: &ActiveSession,
    is_paused: bool,
    snapshot: &PlayerControllerSnapshot,
    now: Instant,
) -> bool {
    let state_changed = is_paused != session.last_paused
        || snapshot.is_muted != session.last_muted
        || snapshot.active_audio_track_index != session.last_audio_idx
        || snapshot.active_subtitle_track_index != session.last_sub_idx;

    if state_changed {
        return true;
    }

    match session.last_progress_at {
        Some(prev) => now.duration_since(prev) >= PROGRESS_REPORT_INTERVAL,
        None => true,
    }
}

fn build_progress_action(
    session: &ActiveSession,
    is_paused: bool,
    snapshot: &PlayerControllerSnapshot,
    volume_level: Option<u32>,
) -> ReportAction {
    ReportAction::Progress(PlaybackProgressInfoDto {
        item_id: session.item_id.clone(),
        position_ticks: ms_to_ticks(snapshot.position_ms),
        media_source_id: session.media_source_id.clone(),
        play_session_id: session.play_session_id.clone(),
        live_stream_id: session.live_stream_id.clone(),
        can_seek: Some(!session.is_live_tv),
        is_paused: Some(is_paused),
        is_muted: Some(snapshot.is_muted),
        audio_stream_index: snapshot.active_audio_track_index.map(|i| i as i32),
        subtitle_stream_index: snapshot.active_subtitle_track_index.map(|i| i as i32),
        volume_level,
        play_method: Some("DirectPlay".to_string()),
        ..Default::default()
    })
}

/// Async coordinator wrapping `PlaybackReporterState` and `JellyfinClient`.
pub struct PlaybackReporter {
    state: Mutex<PlaybackReporterState>,
    jellyfin: Arc<JellyfinClient>,
}

impl PlaybackReporter {
    pub fn new(jellyfin: Arc<JellyfinClient>) -> Self {
        Self {
            state: Mutex::new(PlaybackReporterState::new()),
            jellyfin,
        }
    }

    /// Evaluate a player snapshot without blocking the snapshot broadcast loop.
    pub fn handle_snapshot(
        &self,
        snapshot: &PlayerControllerSnapshot,
        current_request: Option<&PlaybackRequest>,
    ) {
        let actions = self
            .state
            .lock()
            .on_snapshot(snapshot, current_request, Instant::now());
        if actions.is_empty() {
            return;
        }
        let jellyfin = Arc::clone(&self.jellyfin);
        tokio::spawn(async move {
            dispatch_actions(&jellyfin, actions).await;
        });
    }

    /// Stop the active reporting session immediately and flush the stopped report to Jellyfin.
    pub async fn stop_and_report(&self, final_position_ms: Option<u64>) {
        let actions = self.state.lock().on_stop(final_position_ms);
        if actions.is_empty() {
            return;
        }
        dispatch_actions(&self.jellyfin, actions).await;
    }
}

async fn dispatch_actions(jellyfin: &JellyfinClient, actions: Vec<ReportAction>) {
    for action in actions {
        match action {
            ReportAction::Start(info) => {
                if let Err(err) = jellyfin.report_playback_start(info).await {
                    warn!(error = %err, "Failed to report playback start to Jellyfin");
                }
            }
            ReportAction::Progress(info) => {
                if let Err(err) = jellyfin.report_playback_progress(info).await {
                    warn!(error = %err, "Failed to report playback progress to Jellyfin");
                }
            }
            ReportAction::Stopped {
                info,
                close_live_stream_id,
            } => {
                if let Err(err) = jellyfin.report_playback_stopped(info).await {
                    warn!(error = %err, "Failed to report playback stopped to Jellyfin");
                }
                if let Some(live_id) = close_live_stream_id {
                    if let Err(err) = jellyfin.close_live_stream(&live_id).await {
                        warn!(live_stream_id = %live_id, error = %err, "Failed to close Live TV stream");
                    }
                }
            }
            ReportAction::CloseLiveStream(live_id) => {
                if let Err(err) = jellyfin.close_live_stream(&live_id).await {
                    warn!(live_stream_id = %live_id, error = %err, "Failed to close Live TV stream");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jellyx_mpv::PlayerEngineKind;

    fn sample_req(item_id: &str, is_live_tv: bool) -> PlaybackRequest {
        PlaybackRequest {
            item_id: item_id.to_string(),
            item_kind: if is_live_tv { "TvChannel" } else { "Movie" }.to_string(),
            title: "Test".to_string(),
            subtitle: None,
            media_source_id: Some("ms-1".to_string()),
            source_url: "http://127.0.0.1:8096/stream".to_string(),
            live_stream_id: is_live_tv.then(|| "live-99".to_string()),
            play_session_id: Some("sess-1".to_string()),
            is_live_tv,
            start_position_ms: Some(1_500),
            duration_ms: Some(120_000),
            audio_track_index: Some(1),
            subtitle_track_index: Some(2),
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

    fn snap(state: PlayerLifecycleState, pos_ms: u64) -> PlayerControllerSnapshot {
        PlayerControllerSnapshot {
            state,
            is_playing: state == PlayerLifecycleState::Playing,
            position_ms: pos_ms,
            volume: 0.75,
            is_muted: false,
            active_audio_track_index: Some(1),
            active_subtitle_track_index: Some(2),
            ..Default::default()
        }
    }

    #[test]
    fn ms_to_ticks_converts_accurately_and_saturates() {
        assert_eq!(ms_to_ticks(0), 0);
        assert_eq!(ms_to_ticks(1), 10_000);
        assert_eq!(ms_to_ticks(1_500), 15_000_000);
        assert_eq!(ms_to_ticks(u64::MAX), i64::MAX);
    }

    #[test]
    fn reporter_state_machine_start_interval_changes_and_ended() {
        let mut sm = PlaybackReporterState::new();
        let req = sample_req("movie-1", false);
        let t0 = Instant::now();

        // Loading before Playing emits nothing.
        assert!(sm
            .on_snapshot(&snap(PlayerLifecycleState::Loading, 0), Some(&req), t0)
            .is_empty());

        // First Playing emits Start with expected metadata.
        let actions = sm.on_snapshot(&snap(PlayerLifecycleState::Playing, 1_500), Some(&req), t0);
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            ReportAction::Start(info) => {
                assert_eq!(info.item_id, "movie-1");
                assert_eq!(info.media_source_id.as_deref(), Some("ms-1"));
                assert_eq!(info.play_session_id.as_deref(), Some("sess-1"));
                assert_eq!(info.position_ticks, Some(15_000_000));
                assert_eq!(info.play_method.as_deref(), Some("DirectPlay"));
                assert_eq!(info.can_seek, Some(true));
                assert_eq!(info.is_paused, Some(false));
                assert_eq!(info.is_muted, Some(false));
                assert_eq!(info.volume_level, Some(75));
                assert_eq!(info.audio_stream_index, Some(1));
                assert_eq!(info.subtitle_stream_index, Some(2));
            }
            other => panic!("expected Start, got {other:?}"),
        }

        // 5s later with no changes -> throttled.
        assert!(sm
            .on_snapshot(
                &snap(PlayerLifecycleState::Playing, 6_500),
                Some(&req),
                t0 + Duration::from_secs(5),
            )
            .is_empty());

        // 10s later -> periodic Progress.
        let actions = sm.on_snapshot(
            &snap(PlayerLifecycleState::Playing, 11_500),
            Some(&req),
            t0 + Duration::from_secs(10),
        );
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            ReportAction::Progress(info) => {
                assert_eq!(info.position_ticks, 115_000_000);
                assert_eq!(info.is_paused, Some(false));
            }
            other => panic!("expected Progress, got {other:?}"),
        }

        // Immediate pause -> immediate Progress.
        let actions = sm.on_snapshot(
            &snap(PlayerLifecycleState::Paused, 12_000),
            Some(&req),
            t0 + Duration::from_secs(11),
        );
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            ReportAction::Progress(info) => {
                assert_eq!(info.is_paused, Some(true));
                assert_eq!(info.position_ticks, 120_000_000);
            }
            other => panic!("expected Progress(paused), got {other:?}"),
        }

        // Immediate mute toggle -> immediate Progress.
        let mut muted_snap = snap(PlayerLifecycleState::Paused, 12_000);
        muted_snap.is_muted = true;
        let actions = sm.on_snapshot(&muted_snap, Some(&req), t0 + Duration::from_secs(12));
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            ReportAction::Progress(info) if info.is_muted == Some(true)
        ));

        // Track change -> immediate Progress.
        let mut track_snap = muted_snap.clone();
        track_snap.active_audio_track_index = Some(3);
        track_snap.active_subtitle_track_index = None;
        let actions = sm.on_snapshot(&track_snap, Some(&req), t0 + Duration::from_secs(13));
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            ReportAction::Progress(info)
                if info.audio_stream_index == Some(3) && info.subtitle_stream_index.is_none()
        ));

        // Ended -> Stopped with last position ticks, no live stream close.
        let actions = sm.on_snapshot(
            &snap(PlayerLifecycleState::Ended, 120_000),
            Some(&req),
            t0 + Duration::from_secs(14),
        );
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            ReportAction::Stopped {
                info,
                close_live_stream_id,
            } => {
                assert_eq!(info.position_ticks, Some(1_200_000_000));
                assert!(close_live_stream_id.is_none());
            }
            other => panic!("expected Stopped, got {other:?}"),
        }

        // Subsequent stop is idempotent.
        assert!(sm.on_stop(None).is_empty());
    }

    #[test]
    fn live_tv_stop_sets_can_seek_false_and_closes_live_stream() {
        let mut sm = PlaybackReporterState::new();
        let req = sample_req("ch-1", true);
        let t0 = Instant::now();

        let started = sm.on_snapshot(&snap(PlayerLifecycleState::Playing, 0), Some(&req), t0);
        assert!(matches!(
            &started[0],
            ReportAction::Start(info)
                if info.can_seek == Some(false) && info.live_stream_id.as_deref() == Some("live-99")
        ));

        let stopped = sm.on_stop(Some(5_000));
        assert_eq!(stopped.len(), 1);
        match &stopped[0] {
            ReportAction::Stopped {
                info,
                close_live_stream_id,
            } => {
                assert_eq!(info.position_ticks, Some(50_000_000));
                assert_eq!(close_live_stream_id.as_deref(), Some("live-99"));
            }
            other => panic!("expected Stopped with close_live_stream_id, got {other:?}"),
        }
    }

    #[test]
    fn switching_requests_stops_previous_session_before_starting_next() {
        let mut sm = PlaybackReporterState::new();
        let req_a = sample_req("movie-a", false);
        let mut req_b = sample_req("movie-b", false);
        req_b.play_session_id = Some("sess-2".to_string());
        let t0 = Instant::now();

        let _ = sm.on_snapshot(&snap(PlayerLifecycleState::Playing, 10_000), Some(&req_a), t0);
        let actions =
            sm.on_snapshot(&snap(PlayerLifecycleState::Playing, 0), Some(&req_b), t0 + Duration::from_secs(1));
        assert_eq!(actions.len(), 2);
        assert!(matches!(
            &actions[0],
            ReportAction::Stopped { info, .. }
                if info.item_id == "movie-a" && info.position_ticks == Some(100_000_000)
        ));
        assert!(matches!(
            &actions[1],
            ReportAction::Start(info) if info.item_id == "movie-b"
        ));
    }
}
