use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tracing::debug;

/// Snapshot of OS media controls metadata (MPRIS / SMTC).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaControlsState {
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub is_playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
}

type StateListener = Arc<dyn Fn(&MediaControlsState) + Send + Sync>;

/// Lightweight cross-platform hook for system media controls (MPRIS on Linux, SMTC on Windows).
#[derive(Clone, Default)]
pub struct MediaControls {
    state: Arc<Mutex<MediaControlsState>>,
    listener: Arc<Mutex<Option<StateListener>>>,
}

impl MediaControls {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_change<F>(&self, listener: F)
    where
        F: Fn(&MediaControlsState) + Send + Sync + 'static,
    {
        *self.listener.lock() = Some(Arc::new(listener));
    }

    pub fn update(
        &self,
        title: &str,
        subtitle: Option<&str>,
        is_playing: bool,
        position_ms: u64,
        duration_ms: u64,
    ) {
        let next = MediaControlsState {
            active: true,
            title: Some(title.to_string()),
            subtitle: subtitle.map(ToOwned::to_owned),
            is_playing,
            position_ms,
            duration_ms,
        };

        *self.state.lock() = next.clone();
        debug!(
            title = title,
            is_playing = is_playing,
            position_ms = position_ms,
            duration_ms = duration_ms,
            "Updated media controls state"
        );

        let listener = self.listener.lock().clone();
        if let Some(cb) = listener {
            cb(&next);
        }
    }

    pub fn clear(&self) {
        let cleared = MediaControlsState::default();
        *self.state.lock() = cleared.clone();
        debug!("Cleared media controls state");

        let listener = self.listener.lock().clone();
        if let Some(cb) = listener {
            cb(&cleared);
        }
    }

    pub fn snapshot(&self) -> MediaControlsState {
        self.state.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn update_and_clear_notify_listener() {
        let controls = MediaControls::new();
        let events = Arc::new(AtomicUsize::new(0));
        let events_clone = Arc::clone(&events);

        controls.on_change(move |_| {
            events_clone.fetch_add(1, Ordering::SeqCst);
        });

        assert!(!controls.snapshot().active);

        controls.update("Inception", Some("2010"), true, 120_000, 8_880_000);
        let snap = controls.snapshot();
        assert!(snap.active);
        assert_eq!(snap.title.as_deref(), Some("Inception"));
        assert_eq!(snap.subtitle.as_deref(), Some("2010"));
        assert!(snap.is_playing);
        assert_eq!(snap.position_ms, 120_000);
        assert_eq!(snap.duration_ms, 8_880_000);

        controls.clear();
        assert!(!controls.snapshot().active);
        assert!(controls.snapshot().title.is_none());
        assert_eq!(events.load(Ordering::SeqCst), 2);
    }
}
