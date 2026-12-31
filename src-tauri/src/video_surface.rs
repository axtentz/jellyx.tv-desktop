use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jellyx_mpv::MpvPlayerController;
use parking_lot::Mutex;
use serde::Deserialize;
use tauri::{AppHandle, WebviewWindow};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum VideoLayoutMode {
    Hidden,
    Docked {
        #[serde(rename = "controlsHeight", default = "default_controls_height")]
        controls_height: i32,
    },
    Collapsed,
}

fn default_controls_height() -> i32 {
    122
}

impl Default for VideoLayoutMode {
    fn default() -> Self {
        Self::Hidden
    }
}

/// Computes the clamped WebView control-bar height while the video surface is docked.
pub fn compute_docked_webview_height(requested: i32, container_height: i32) -> i32 {
    if container_height <= 0 {
        requested.clamp(44, 420)
    } else if container_height <= 340 {
        requested.clamp(40, (container_height * 35 / 100).max(44))
    } else {
        requested
            .clamp(48, (container_height * 48 / 100).max(96))
            .min(420)
    }
}

/// Computes the vertical `gtk::Paned` divider position for the given layout mode and container height.
pub fn compute_paned_position(mode: VideoLayoutMode, container_height: i32) -> i32 {
    match mode {
        VideoLayoutMode::Hidden => 0,
        VideoLayoutMode::Docked { controls_height } => {
            if container_height > 0 {
                (container_height
                    - compute_docked_webview_height(controls_height, container_height))
                .max(1)
            } else {
                400
            }
        }
        VideoLayoutMode::Collapsed => {
            if container_height > 0 {
                (container_height - 1).max(1)
            } else {
                400
            }
        }
    }
}

type LayoutFn = dyn Fn(VideoLayoutMode, u64, Option<mpsc::Sender<()>>) + Send + Sync;

pub struct VideoSurface {
    layout_fn: Mutex<Option<Arc<LayoutFn>>>,
    desired_mode: Arc<Mutex<VideoLayoutMode>>,
    layout_seq: Arc<AtomicU64>,
}

impl Default for VideoSurface {
    fn default() -> Self {
        Self {
            layout_fn: Mutex::new(None),
            desired_mode: Arc::new(Mutex::new(VideoLayoutMode::Hidden)),
            layout_seq: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl VideoSurface {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_layout(&self, mode: VideoLayoutMode) {
        let seq = self.layout_seq.fetch_add(1, Ordering::SeqCst) + 1;
        *self.desired_mode.lock() = mode;
        let func = self.layout_fn.lock().clone();
        if let Some(f) = func {
            f(mode, seq, None);
        }
    }

    /// Apply a layout transition on the UI main thread and wait briefly (up to 500ms)
    /// for GTK/X11 to commit the widget visibility/packing before starting playback.
    pub fn set_layout_and_wait(&self, mode: VideoLayoutMode) {
        let seq = self.layout_seq.fetch_add(1, Ordering::SeqCst) + 1;
        *self.desired_mode.lock() = mode;
        let func = self.layout_fn.lock().clone();
        if let Some(f) = func {
            let (tx, rx) = mpsc::channel();
            f(mode, seq, Some(tx));
            let _ = rx.recv_timeout(Duration::from_millis(500));
        }
    }

    #[allow(dead_code)]
    pub fn current_mode(&self) -> VideoLayoutMode {
        *self.desired_mode.lock()
    }

    #[cfg(target_os = "linux")]
    pub fn setup_linux(
        &self,
        app: AppHandle,
        window: &WebviewWindow,
        player: Arc<MpvPlayerController>,
        floating_flag: Arc<AtomicBool>,
    ) -> Result<Option<i64>, String> {
        use std::cell::Cell;
        use gdk::prelude::*;
        use gtk::prelude::*;
        use tauri::{Emitter, Manager};
        use tracing::{info, warn};

        let vbox = window.default_vbox().map_err(|e| e.to_string())?;
        let webview_widget = vbox
            .children()
            .into_iter()
            .next()
            .ok_or_else(|| "No child WebView widget found inside default_vbox".to_string())?;

        if let Some(screen) = gdk::Screen::default() {
            let css = "\
#jellyx-video-paned > separator {
  min-height: 0px;
  min-width: 0px;
  margin: 0px;
  padding: 0px;
  border: none;
  background: transparent;
}
";
            let provider = gtk::CssProvider::new();
            if let Err(err) = provider.load_from_data(css.as_bytes()) {
                warn!(error = %err, "Failed to load jellyx-video-paned separator CSS");
            } else {
                gtk::StyleContext::add_provider_for_screen(
                    &screen,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
        }

        let paned = gtk::Paned::new(gtk::Orientation::Vertical);
        paned.set_widget_name("jellyx-video-paned");
        paned.set_wide_handle(false);
        paned.set_hexpand(true);
        paned.set_vexpand(true);

        let mpv_host = gtk::EventBox::new();
        mpv_host.set_widget_name("jellyx-mpv-host");
        mpv_host.set_visible_window(true);
        mpv_host.set_app_paintable(true);
        mpv_host.set_hexpand(true);
        mpv_host.set_vexpand(true);
        mpv_host.set_size_request(0, 0);

        // Paint solid black background on the dedicated libmpv host surface.
        mpv_host.connect_draw(|widget, cr| {
            let alloc = widget.allocation();
            cr.set_source_rgb(0.0, 0.0, 0.0);
            cr.rectangle(0.0, 0.0, alloc.width() as f64, alloc.height() as f64);
            let _ = cr.fill();
            gtk::glib::Propagation::Proceed
        });

        mpv_host.add_events(gdk::EventMask::BUTTON_PRESS_MASK | gdk::EventMask::POINTER_MOTION_MASK);
        let click_app = app.clone();
        let click_floating = Arc::clone(&floating_flag);
        mpv_host.connect_button_press_event(move |_widget, event| {
            let win_opt = click_app.get_webview_window("main");
            let is_floating = click_floating.load(Ordering::SeqCst);
            if event.event_type() == gdk::EventType::DoubleButtonPress {
                if is_floating {
                    let _ = click_app.emit("window:floating-exit-requested", ());
                } else if let Some(ref win) = win_opt {
                    if let Ok(fs) = win.is_fullscreen() {
                        let _ = win.set_fullscreen(!fs);
                    }
                }
            } else if event.event_type() == gdk::EventType::ButtonPress {
                let is_alt = event.state().contains(gdk::ModifierType::MOD1_MASK);
                if (event.button() == 2 || (event.button() == 1 && is_alt)) && is_floating {
                    if let Some(ref win) = win_opt {
                        let _ = win.start_dragging();
                    }
                } else if event.button() == 1 {
                    let _ = click_app.emit("player:surface-click", ());
                }
            }
            if let Some(win) = win_opt {
                if let Ok(vbox) = win.default_vbox() {
                    if let Some(paned) = vbox
                        .children()
                        .into_iter()
                        .find(|w| w.widget_name() == "jellyx-video-paned")
                        .and_then(|w| w.downcast::<gtk::Paned>().ok())
                    {
                        if let Some(web_c) = paned.child2() {
                            web_c.grab_focus();
                        }
                    }
                }
            }
            gtk::glib::Propagation::Proceed
        });

        let motion_app = app.clone();
        let last_motion = Cell::new(Option::<Instant>::None);
        mpv_host.connect_motion_notify_event(move |_widget, _event| {
            let now = Instant::now();
            let should_emit = match last_motion.get() {
                Some(prev) => now.duration_since(prev) >= Duration::from_millis(250),
                None => true,
            };
            if should_emit {
                last_motion.set(Some(now));
                let _ = motion_app.emit("player:surface-activity", ());
            }
            gtk::glib::Propagation::Proceed
        });

        // Recompute paned divider position dynamically as the window is resized.
        let mode_for_alloc = Arc::clone(&self.desired_mode);
        let last_alloc = Cell::new((-1i32, -1i32));
        paned.connect_size_allocate(move |p, alloc| {
            let mode = *mode_for_alloc.lock();
            let h = alloc.height();
            let pos = compute_paned_position(mode, h);
            if last_alloc.get() != (h, pos) {
                last_alloc.set((h, pos));
                if p.position() != pos {
                    p.set_position(pos);
                }
            }
        });

        vbox.remove(&webview_widget);
        vbox.pack_start(&paned, true, true, 0);
        paned.pack1(&mpv_host, true, true);
        paned.pack2(&webview_widget, false, true);

        webview_widget.set_size_request(0, 0);
        mpv_host.set_size_request(0, 0);

        paned.show();
        webview_widget.show();
        // Briefly realize/show so X11 assigns a real child XID for libmpv.
        mpv_host.show();
        mpv_host.realize();

        let wid = mpv_host.window().and_then(|gdk_win| {
            gdk_win
                .downcast::<gdkx11::X11Window>()
                .ok()
                .map(|x11_win| x11_win.xid() as i64)
        });

        if let Some(xid) = wid {
            if let Err(err) = player.attach_wid(xid) {
                warn!(wid = xid, error = %err, "Failed to attach dedicated EventBox XID to libmpv");
            } else {
                info!(wid = xid, "Attached dedicated libmpv EventBox XID");
            }
        } else {
            warn!("Could not obtain X11 XID for dedicated libmpv EventBox");
        }

        // Start in catalog mode: WebView fills 100% of the window.
        mpv_host.set_visible(false);
        paned.set_position(0);

        let app_for_layout = app.clone();
        let seq_for_layout = Arc::clone(&self.layout_seq);
        *self.layout_fn.lock() = Some(Arc::new(move |mode, seq, done_tx| {
            let app_c = app_for_layout.clone();
            let seq_c = Arc::clone(&seq_for_layout);
            let _ = app_for_layout.run_on_main_thread(move || {
                let _notify = done_tx;
                if seq_c.load(Ordering::SeqCst) != seq {
                    if let Some(tx) = _notify {
                        let _ = tx.send(());
                    }
                    return;
                }
                let Some(win) = app_c.get_webview_window("main") else {
                    return;
                };
                let Ok(vbox) = win.default_vbox() else {
                    return;
                };
                let Some(paned) = vbox
                    .children()
                    .into_iter()
                    .find(|w| w.widget_name() == "jellyx-video-paned")
                    .and_then(|w| w.downcast::<gtk::Paned>().ok())
                else {
                    return;
                };
                let Some(mpv_c) = paned.child1() else {
                    return;
                };
                let Some(web_c) = paned.child2() else {
                    return;
                };
                let container_h = paned.allocated_height();
                let pos = compute_paned_position(mode, container_h);
                match mode {
                    VideoLayoutMode::Hidden => {
                        mpv_c.set_visible(false);
                        web_c.set_size_request(0, 0);
                        paned.set_position(0);
                    }
                    VideoLayoutMode::Docked { .. } => {
                        mpv_c.set_visible(true);
                        mpv_c.realize();
                        web_c.set_size_request(0, 0);
                        paned.set_position(pos);
                    }
                    VideoLayoutMode::Collapsed => {
                        mpv_c.set_visible(true);
                        mpv_c.realize();
                        web_c.set_size_request(0, 0);
                        paned.set_position(pos);
                        web_c.grab_focus();
                    }
                }
                paned.queue_resize();
                vbox.queue_resize();
                if let Some(display) = gdk::Display::default() {
                    display.sync();
                }
                if let Some(tx) = _notify {
                    let _ = tx.send(());
                }
            });
        }));

        Ok(wid)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn setup_other(
        &self,
        window: &WebviewWindow,
        player: Arc<MpvPlayerController>,
    ) -> Option<i64> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use tracing::{info, warn};

        let handle = window.window_handle().ok()?;
        let wid = match handle.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as i64),
            RawWindowHandle::Xlib(h) => (h.window != 0).then_some(h.window as i64),
            RawWindowHandle::Xcb(h) => Some(h.window.get() as i64),
            _ => None,
        }?;

        if let Err(err) = player.attach_wid(wid) {
            warn!(wid = wid, error = %err, "Failed to attach native window handle to libmpv");
        } else {
            info!(wid = wid, "Attached native window handle to libmpv");
        }
        Some(wid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docked_webview_height_without_container_clamps_44_to_420() {
        assert_eq!(compute_docked_webview_height(10, 0), 44);
        assert_eq!(compute_docked_webview_height(148, 0), 148);
        assert_eq!(compute_docked_webview_height(900, -5), 420);
    }

    #[test]
    fn docked_webview_height_compact_container() {
        assert_eq!(compute_docked_webview_height(148, 200), 70);
        assert_eq!(compute_docked_webview_height(10, 200), 40);
        assert_eq!(compute_docked_webview_height(148, 100), 44);
        assert_eq!(compute_docked_webview_height(148, 340), 119);
    }

    #[test]
    fn docked_webview_height_normal_and_large_container() {
        assert_eq!(compute_docked_webview_height(10, 720), 48);
        assert_eq!(compute_docked_webview_height(148, 720), 148);
        assert_eq!(compute_docked_webview_height(600, 720), 345);
        assert_eq!(compute_docked_webview_height(600, 1080), 420);
    }

    #[test]
    fn paned_position_matches_layout_modes() {
        assert_eq!(default_controls_height(), 122);

        assert_eq!(compute_paned_position(VideoLayoutMode::Hidden, 0), 0);
        assert_eq!(compute_paned_position(VideoLayoutMode::Hidden, -10), 0);
        assert_eq!(compute_paned_position(VideoLayoutMode::Hidden, 720), 0);

        assert_eq!(
            compute_paned_position(VideoLayoutMode::Docked { controls_height: 122 }, 0),
            400
        );
        assert_eq!(
            compute_paned_position(VideoLayoutMode::Docked { controls_height: 122 }, -5),
            400
        );
        assert_eq!(
            compute_paned_position(VideoLayoutMode::Docked { controls_height: 122 }, 720),
            598
        );
        assert_eq!(
            compute_paned_position(VideoLayoutMode::Docked { controls_height: 122 }, 1080),
            958
        );
        assert_eq!(
            compute_paned_position(VideoLayoutMode::Docked { controls_height: 122 }, 200),
            130
        );
        assert_eq!(
            compute_paned_position(VideoLayoutMode::Docked { controls_height: 122 }, 40),
            1
        );

        assert_eq!(compute_paned_position(VideoLayoutMode::Collapsed, 0), 400);
        assert_eq!(compute_paned_position(VideoLayoutMode::Collapsed, -1), 400);
        assert_eq!(compute_paned_position(VideoLayoutMode::Collapsed, 1), 1);
        assert_eq!(compute_paned_position(VideoLayoutMode::Collapsed, 720), 719);
        assert_eq!(
            compute_paned_position(VideoLayoutMode::Collapsed, 1080),
            1079
        );
    }
}
