use parking_lot::Mutex;
use tracing::{debug, warn};

#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};

#[cfg(target_os = "windows")]
const ES_CONTINUOUS: u32 = 0x8000_0000;
#[cfg(target_os = "windows")]
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
#[cfg(target_os = "windows")]
const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;

#[cfg(target_os = "windows")]
extern "system" {
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

struct InhibitorState {
    active: bool,
    #[cfg(target_os = "linux")]
    child: Option<Child>,
}

/// Prevents the display and system from sleeping while media playback is active.
pub struct PowerInhibitor {
    state: Mutex<InhibitorState>,
}

impl Default for PowerInhibitor {
    fn default() -> Self {
        Self::new()
    }
}

impl PowerInhibitor {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(InhibitorState {
                active: false,
                #[cfg(target_os = "linux")]
                child: None,
            }),
        }
    }

    pub fn set_inhibited(&self, active: bool) {
        let mut state = self.state.lock();
        if state.active == active {
            return;
        }

        if active {
            #[cfg(target_os = "linux")]
            {
                match Command::new("systemd-inhibit")
                    .args([
                        "--what=idle:sleep",
                        "--who=JellyX.TV",
                        "--why=Media playback",
                        "--mode=block",
                        "sleep",
                        "infinity",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(child) => {
                        debug!(pid = child.id(), "Activated systemd-inhibit guard");
                        state.child = Some(child);
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "systemd-inhibit unavailable; continuing without OS sleep lock"
                        );
                        state.child = None;
                    }
                }
            }

            #[cfg(target_os = "windows")]
            {
                // SAFETY: Calling Win32 SetThreadExecutionState with documented flags.
                let prev = unsafe {
                    SetThreadExecutionState(
                        ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
                    )
                };
                if prev == 0 {
                    warn!("SetThreadExecutionState failed to activate power inhibition");
                } else {
                    debug!("Activated Windows power inhibition");
                }
            }

            state.active = true;
        } else {
            Self::release_locked(&mut state);
        }
    }

    pub fn is_inhibited(&self) -> bool {
        self.state.lock().active
    }

    fn release_locked(state: &mut InhibitorState) {
        #[cfg(target_os = "linux")]
        if let Some(mut child) = state.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            debug!("Released systemd-inhibit guard");
        }

        #[cfg(target_os = "windows")]
        if state.active {
            // SAFETY: Calling Win32 SetThreadExecutionState to clear requirements.
            let _ = unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            debug!("Released Windows power inhibition");
        }

        state.active = false;
    }
}

impl Drop for PowerInhibitor {
    fn drop(&mut self) {
        let state = self.state.get_mut();
        if state.active {
            Self::release_locked(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_and_drops_cleanly() {
        let inhibitor = PowerInhibitor::new();
        assert!(!inhibitor.is_inhibited());

        inhibitor.set_inhibited(true);
        assert!(inhibitor.is_inhibited());

        // Idempotent second call
        inhibitor.set_inhibited(true);
        assert!(inhibitor.is_inhibited());

        inhibitor.set_inhibited(false);
        assert!(!inhibitor.is_inhibited());

        // Active on drop should clean up without panicking
        inhibitor.set_inhibited(true);
        assert!(inhibitor.is_inhibited());
        drop(inhibitor);
    }
}
