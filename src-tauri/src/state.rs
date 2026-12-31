use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use jellyx_core::{FileKeyValueStore, PlatformCapabilities, PreferencesStore};
use jellyx_jellyfin::{
    JellyfinClient, JellyfinClientConfig, RatingsConfig, RatingsRepository, SessionEventManager,
    SessionEventManagerConfig, SetupConfig, SetupRepository, StringKvStore,
};
use jellyx_mpv::{is_libmpv_available, MpvPlayerController};
use jellyx_os::{detect_capabilities, DeviceIdentity, MediaControls, PowerInhibitor};
use parking_lot::Mutex;
use tracing::warn;

/// Adapter bridging `jellyx_core::FileKeyValueStore` to `jellyx_jellyfin::StringKvStore`.
pub struct CoreStringKvStore {
    store: Arc<FileKeyValueStore>,
}

impl CoreStringKvStore {
    pub fn new(store: Arc<FileKeyValueStore>) -> Self {
        Self { store }
    }
}

impl StringKvStore for CoreStringKvStore {
    fn get(&self, key: &str) -> Option<String> {
        match self.store.get_string(key) {
            Ok(val) => val,
            Err(err) => {
                warn!(key = key, error = %err, "Failed reading key from FileKeyValueStore");
                None
            }
        }
    }

    fn set(&self, key: &str, value: &str) {
        if let Err(err) = self.store.set_string(key, value, None) {
            warn!(key = key, error = %err, "Failed writing key to FileKeyValueStore");
        }
    }

    fn remove(&self, key: &str) {
        if let Err(err) = self.store.remove(key) {
            warn!(key = key, error = %err, "Failed removing key from FileKeyValueStore");
        }
    }
}

use crate::playback_reporter::PlaybackReporter;
use crate::telemetry::{DebugTelemetry, DebugTelemetryConfig, SanitizedRingLogBuffer};
use crate::video_surface::VideoSurface;

#[derive(Debug, Clone)]
pub struct FloatingWindowState {
    pub saved_size: Option<(u32, u32)>,
    pub saved_position: Option<(i32, i32)>,
    pub was_maximized: bool,
    pub was_fullscreen: bool,
    pub last_mini_size: (f64, f64),
    pub hyprland_was_tiled: bool,
    pub hyprland_was_pinned: bool,
}

impl Default for FloatingWindowState {
    fn default() -> Self {
        Self {
            saved_size: None,
            saved_position: None,
            was_maximized: false,
            was_fullscreen: false,
            last_mini_size: (480.0, 270.0),
            hyprland_was_tiled: false,
            hyprland_was_pinned: false,
        }
    }
}

/// Shared application state managed by Tauri.
pub struct AppState {
    pub store: Arc<FileKeyValueStore>,
    pub prefs: Arc<PreferencesStore>,
    pub identity: Arc<DeviceIdentity>,
    pub power: Arc<PowerInhibitor>,
    pub media_controls: Arc<MediaControls>,
    pub jellyfin: Arc<JellyfinClient>,
    pub setup: Arc<SetupRepository>,
    pub ratings: Arc<RatingsRepository>,
    pub session: Arc<SessionEventManager>,
    pub player: Arc<MpvPlayerController>,
    pub playback_reporter: Arc<PlaybackReporter>,
    pub video_surface: Arc<VideoSurface>,
    pub telemetry: Arc<DebugTelemetry>,
    pub floating_active: Arc<AtomicBool>,
    pub floating_state: Mutex<FloatingWindowState>,
    pub load_gen: AtomicU64,
    pub capabilities: PlatformCapabilities,
    pub mpv_available: bool,
    cleaned_up: AtomicBool,
}

impl AppState {
    pub fn initialize(ring_buffer: Arc<SanitizedRingLogBuffer>) -> Result<Self, String> {
        let store = Arc::new(
            FileKeyValueStore::open_default()
                .map_err(|err| format!("Failed to open persistent store: {err}"))?,
        );
        let prefs = Arc::new(PreferencesStore::new(Arc::clone(&store)));
        let identity = Arc::new(
            DeviceIdentity::load_or_create(&store)
                .map_err(|err| format!("Failed to initialize device identity: {err}"))?,
        );
        let power = Arc::new(PowerInhibitor::new());
        let media_controls = Arc::new(MediaControls::new());
        let capabilities = detect_capabilities();
        let mpv_available = is_libmpv_available();

        let kv_adapter: Arc<dyn StringKvStore> = Arc::new(CoreStringKvStore::new(Arc::clone(&store)));

        let jf_config = JellyfinClientConfig::new(identity.device_name(), identity.device_id());
        let jellyfin_client = JellyfinClient::new(jf_config)
            .map_err(|err| format!("Failed to initialize Jellyfin HTTP client: {err}"))?;

        let setup_config = SetupConfig {
            default_server_url: env_non_empty("JELLYX_DEFAULT_SERVER_URL"),
            fallback_server_url: env_non_empty("JELLYX_FALLBACK_SERVER_URL"),
            default_server_name: env_non_empty("JELLYX_DEFAULT_SERVER_NAME"),
        };

        let setup = Arc::new(SetupRepository::new(
            jellyfin_client.clone(),
            Arc::clone(&kv_adapter),
            setup_config,
        ));

        // Hydrate Jellyfin client credentials from persisted active server, if any.
        let mut initial_base_url = None;
        let mut initial_token = None;
        if let Some(server) = setup.get_current_server() {
            if !server.active_address.trim().is_empty() {
                jellyfin_client.set_base_url(&server.active_address);
                initial_base_url = Some(server.active_address.clone());
            }
            if let Some(user) = &server.user {
                if !user.access_token.is_empty() {
                    jellyfin_client.set_auth(Some(user.access_token.clone()), Some(user.id.clone()));
                    initial_token = Some(user.access_token.clone());
                }
            }
        }

        let jellyfin = Arc::new(jellyfin_client);
        let ratings = Arc::new(RatingsRepository::new(
            RatingsConfig::from_env(),
            Some(Arc::clone(&kv_adapter)),
        ));

        let mut ws_config = SessionEventManagerConfig::new(identity.device_id());
        ws_config.base_url = initial_base_url;
        ws_config.access_token = initial_token;
        let session = Arc::new(SessionEventManager::new(ws_config));

        // Post client capabilities automatically whenever the session WebSocket connects.
        let jf_for_ws = Arc::clone(&jellyfin);
        session.set_on_open_handler(Some(Arc::new(move || {
            let client = Arc::clone(&jf_for_ws);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = client.post_capabilities(None, None, None).await;
                });
            }
        })));

        let player = Arc::new(MpvPlayerController::with_real_backend());
        let playback_reporter = Arc::new(PlaybackReporter::new(Arc::clone(&jellyfin)));
        let video_surface = Arc::new(VideoSurface::new());

        let setup_for_user = Arc::clone(&setup);
        let telemetry = Arc::new(DebugTelemetry::new(
            DebugTelemetryConfig::from_env(),
            Arc::clone(&store),
            identity.device_id(),
            Arc::new(move || {
                setup_for_user
                    .get_current_server()
                    .and_then(|s| s.user)
                    .map(|u| u.name)
            }),
            ring_buffer,
        ));

        let telemetry_for_net = Arc::clone(&telemetry);
        jellyfin.set_network_error_handler(Some(Arc::new(move |url, msg, status| {
            telemetry_for_net.report_network_error(url, msg, status);
        })));

        Ok(Self {
            store,
            prefs,
            identity,
            power,
            media_controls,
            jellyfin,
            setup,
            ratings,
            session,
            player,
            playback_reporter,
            video_surface,
            telemetry,
            floating_active: Arc::new(AtomicBool::new(false)),
            floating_state: Mutex::new(FloatingWindowState::default()),
            load_gen: AtomicU64::new(0),
            capabilities,
            mpv_available,
            cleaned_up: AtomicBool::new(false),
        })
    }

    /// Idempotently releases session WebSocket, OS power lock, media controls, and libmpv.
    pub async fn shutdown(&self) {
        if self.cleaned_up.swap(true, Ordering::SeqCst) {
            return;
        }
        let pos_ms = self.player.get_snapshot().position_ms;
        self.playback_reporter.stop_and_report(Some(pos_ms)).await;
        self.session.stop();
        self.power.set_inhibited(false);
        self.media_controls.clear();
        self.player.dispose().await;
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
