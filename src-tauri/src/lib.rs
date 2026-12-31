mod commands;
#[cfg(debug_assertions)]
mod live_desktop_e2e;
mod playback_reporter;
mod state;
mod telemetry;
mod video_surface;

use std::sync::Arc;

use jellyx_mpv::PlayerLifecycleState;
use tauri::{Emitter, Manager, WindowEvent};
use tracing::warn;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::commands::{jellyfin, player, setup, system};
use crate::state::AppState;
use crate::telemetry::{
    SanitizedRingLogBuffer, TelemetryErrorContext, TelemetryLogLayer, TelemetryPlaybackContext,
};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let ring_buffer = Arc::new(SanitizedRingLogBuffer::new(150));
    let _ = tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with(tracing_subscriber::fmt::layer())
        .with(TelemetryLogLayer::new(Arc::clone(&ring_buffer)))
        .try_init();

    let app_state =
        AppState::initialize(ring_buffer).expect("Failed to initialize JellyX.TV AppState");

    let telemetry_for_panic = Arc::clone(&app_state.telemetry);
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic payload".to_string());
        let loc = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        telemetry_for_panic.handle_panic(&msg, loc.as_deref());
        prev_hook(info);
    }));

    tauri::Builder::default()
        .manage(app_state)
        .setup(|app| {
            let state = app.state::<AppState>();

            state.telemetry.send_session_start();

            if let Some(window) = app.get_webview_window("main") {
                #[cfg(target_os = "linux")]
                {
                    if let Err(err) = state.video_surface.setup_linux(
                        app.handle().clone(),
                        &window,
                        Arc::clone(&state.player),
                        Arc::clone(&state.floating_active),
                    ) {
                        warn!(error = %err, "Failed to setup dedicated Linux libmpv surface");
                    }
                }
                #[cfg(not(target_os = "linux"))]
                {
                    state
                        .video_surface
                        .setup_other(&window, Arc::clone(&state.player));
                }
            }

            // Forward player snapshots, keep OS power inhibitor in sync, and report progress to Jellyfin.
            {
                let app_handle = app.handle().clone();
                let mut rx = state.player.subscribe();
                let power = Arc::clone(&state.power);
                let player_for_reporter = Arc::clone(&state.player);
                let playback_reporter = Arc::clone(&state.playback_reporter);
                let telemetry_for_player = Arc::clone(&state.telemetry);
                let mut last_state = PlayerLifecycleState::Idle;
                tauri::async_runtime::spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(snapshot) => {
                                power.set_inhibited(snapshot.is_playing);
                                let _ = app_handle.emit("player:snapshot", &snapshot);
                                let current_req = player_for_reporter.current_request();
                                playback_reporter.handle_snapshot(&snapshot, current_req.as_ref());
                                if snapshot.state == PlayerLifecycleState::Error
                                    && last_state != PlayerLifecycleState::Error
                                {
                                    let pb = current_req.as_ref().map(|req| {
                                        TelemetryPlaybackContext {
                                            item_id: Some(req.item_id.clone()),
                                            item_name: Some(req.title.clone()),
                                            play_method: Some(if snapshot.telemetry.is_direct_play {
                                                "DirectPlay".to_string()
                                            } else {
                                                "Transcode".to_string()
                                            }),
                                            video_codec: snapshot.telemetry.codec_video.clone(),
                                            audio_codec: snapshot.telemetry.codec_audio.clone(),
                                            is_dolby_vision: snapshot
                                                .telemetry
                                                .hdr_mode
                                                .as_deref()
                                                .is_some_and(|h| {
                                                    h.to_ascii_lowercase().contains("dolby")
                                                }),
                                        }
                                    });
                                    telemetry_for_player.report_playback_error(
                                        pb,
                                        TelemetryErrorContext {
                                            code: "PLAYER_STATE_ERROR".to_string(),
                                            message: snapshot
                                                .error_message
                                                .clone()
                                                .unwrap_or_else(|| "Playback error".to_string()),
                                            domain: "libmpv".to_string(),
                                            http_status: None,
                                            is_fatal: false,
                                        },
                                        None,
                                    );
                                }
                                last_state = snapshot.state;
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }

            // Forward Jellyfin session alerts (DisplayMessage, ForceStopPlayback, SessionRevoked).
            {
                let app_handle = app.handle().clone();
                let mut rx = state.session.subscribe_alerts();
                tauri::async_runtime::spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(alert) => {
                                let _ = app_handle.emit("session:alert", &alert);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }

            // Forward SyncPlay events.
            {
                let app_handle = app.handle().clone();
                let mut rx = state.session.subscribe_syncplay();
                tauri::async_runtime::spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(event) => {
                                let _ = app_handle.emit("session:syncplay", &event);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }

            #[cfg(debug_assertions)]
            live_desktop_e2e::maybe_spawn(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, WindowEvent::CloseRequested { .. }) {
                let state = window.state::<AppState>();
                tauri::async_runtime::block_on(state.shutdown());
            }
        })
        .invoke_handler(tauri::generate_handler![
            // system & telemetry
            system::app_bootstrap,
            system::os_get_capabilities,
            system::os_get_device_id,
            system::os_get_device_name,
            system::os_toggle_fullscreen,
            system::os_set_fullscreen,
            system::os_set_player_layout,
            system::os_set_floating_mini_player,
            system::os_is_floating_mini_player,
            system::os_start_dragging,
            system::telemetry_get_status,
            system::telemetry_send_manual_report,
            system::telemetry_report_error,
            system::os_exit_app,
            // setup / prefs / storage (17)
            setup::prefs_load,
            setup::prefs_save,
            setup::storage_get,
            setup::storage_set,
            setup::storage_remove,
            setup::storage_clear,
            setup::setup_get_servers,
            setup::setup_get_current_server_id,
            setup::setup_get_current_server,
            setup::setup_set_current_server,
            setup::setup_remove_server,
            setup::setup_clear_user_credentials,
            setup::setup_seed_default_server,
            setup::setup_add_server,
            setup::setup_connect_with_failover,
            setup::setup_login,
            setup::setup_login_quick_connect,
            // jellyfin / ratings / session (50)
            jellyfin::jf_set_base_url,
            jellyfin::jf_set_auth,
            jellyfin::jf_get_public_system_info,
            jellyfin::jf_get_current_user,
            jellyfin::jf_authenticate_by_name,
            jellyfin::jf_is_quick_connect_enabled,
            jellyfin::jf_initiate_quick_connect,
            jellyfin::jf_get_quick_connect_state,
            jellyfin::jf_authenticate_with_quick_connect,
            jellyfin::jf_post_capabilities,
            jellyfin::jf_get_views,
            jellyfin::jf_get_resume_items,
            jellyfin::jf_get_next_up,
            jellyfin::jf_get_latest_media,
            jellyfin::jf_get_genres,
            jellyfin::jf_get_studios,
            jellyfin::jf_get_suggestions,
            jellyfin::jf_get_favorite_items,
            jellyfin::jf_get_person,
            jellyfin::jf_get_person_items,
            jellyfin::jf_search_items,
            jellyfin::jf_get_items_by_filter,
            jellyfin::jf_get_query_filters,
            jellyfin::jf_get_item,
            jellyfin::jf_get_seasons,
            jellyfin::jf_get_episodes,
            jellyfin::jf_get_similar_items,
            jellyfin::jf_mark_played,
            jellyfin::jf_set_favorite,
            jellyfin::jf_get_live_tv_channel,
            jellyfin::jf_get_live_tv_channels,
            jellyfin::jf_get_live_tv_programs,
            jellyfin::jf_close_live_stream,
            jellyfin::jf_get_playback_info,
            jellyfin::jf_report_playback_start,
            jellyfin::jf_report_playback_progress,
            jellyfin::jf_report_playback_stopped,
            jellyfin::jf_get_media_segments,
            jellyfin::jf_get_intro_skipper_timestamps,
            jellyfin::jf_syncplay_list_groups,
            jellyfin::jf_syncplay_create_group,
            jellyfin::jf_syncplay_join_group,
            jellyfin::jf_syncplay_leave_group,
            jellyfin::jf_syncplay_send_command,
            jellyfin::ratings_get_enriched,
            jellyfin::session_set_credentials,
            jellyfin::session_start,
            jellyfin::session_stop,
            jellyfin::session_suspend,
            jellyfin::session_resume,
            // player (19)
            player::mpv_get_snapshot,
            player::mpv_load,
            player::mpv_play,
            player::mpv_pause,
            player::mpv_toggle_play_pause,
            player::mpv_stop,
            player::mpv_seek_to,
            player::mpv_seek_by,
            player::mpv_select_audio_track,
            player::mpv_select_subtitle_track,
            player::mpv_set_volume,
            player::mpv_set_muted,
            player::mpv_set_playback_rate,
            player::mpv_set_zoom_mode,
            player::mpv_skip_active_segment,
            player::mpv_suspend,
            player::mpv_force_stop,
            player::mpv_reset_concurrent_block,
            player::mpv_dispose,
        ])
        .run(tauri::generate_context!())
        .expect("error while running JellyX.TV desktop application");
}
