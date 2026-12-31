pub mod capabilities;
pub mod error;
pub mod media_controls;
pub mod power;
pub mod window_embed;

pub use capabilities::{
    detect_capabilities, detect_display_server, detect_total_ram_mb, resolve_ram_profile,
    DeviceIdentity, DisplayServer,
};
pub use error::OsError;
pub use media_controls::{MediaControls, MediaControlsState};
pub use power::PowerInhibitor;
pub use window_embed::{configure_linux_gdk_backend, EmbedSurfaceTracker, WindowEmbedConfig};
