//! Dynamic `libmpv` C API bindings matching `/usr/include/mpv/client.h` (`libmpv 2.5.0`).
//!
//! Uses `libloading` so the crate compiles without bindgen or libclang.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_ulong, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;

use libloading::Library;
use thiserror::Error;

/// `MPV_MAKE_VERSION(2, 5)` from `/usr/include/mpv/client.h`.
pub const MPV_CLIENT_API_VERSION: c_ulong = (2 << 16) | 5;

// `enum mpv_error`
pub const MPV_ERROR_SUCCESS: c_int = 0;
pub const MPV_ERROR_EVENT_QUEUE_FULL: c_int = -1;
pub const MPV_ERROR_NOMEM: c_int = -2;
pub const MPV_ERROR_UNINITIALIZED: c_int = -3;
pub const MPV_ERROR_INVALID_PARAMETER: c_int = -4;
pub const MPV_ERROR_OPTION_NOT_FOUND: c_int = -5;
pub const MPV_ERROR_OPTION_FORMAT: c_int = -6;
pub const MPV_ERROR_OPTION_ERROR: c_int = -7;
pub const MPV_ERROR_PROPERTY_NOT_FOUND: c_int = -8;
pub const MPV_ERROR_PROPERTY_FORMAT: c_int = -9;
pub const MPV_ERROR_PROPERTY_UNAVAILABLE: c_int = -10;
pub const MPV_ERROR_PROPERTY_ERROR: c_int = -11;
pub const MPV_ERROR_COMMAND: c_int = -12;
pub const MPV_ERROR_LOADING_FAILED: c_int = -13;
pub const MPV_ERROR_AO_INIT_FAILED: c_int = -14;
pub const MPV_ERROR_VO_INIT_FAILED: c_int = -15;
pub const MPV_ERROR_NOTHING_TO_PLAY: c_int = -16;
pub const MPV_ERROR_UNKNOWN_FORMAT: c_int = -17;
pub const MPV_ERROR_UNSUPPORTED: c_int = -18;
pub const MPV_ERROR_NOT_IMPLEMENTED: c_int = -19;
pub const MPV_ERROR_GENERIC: c_int = -20;

// `enum mpv_format`
pub const MPV_FORMAT_NONE: c_int = 0;
pub const MPV_FORMAT_STRING: c_int = 1;
pub const MPV_FORMAT_OSD_STRING: c_int = 2;
pub const MPV_FORMAT_FLAG: c_int = 3;
pub const MPV_FORMAT_INT64: c_int = 4;
pub const MPV_FORMAT_DOUBLE: c_int = 5;
pub const MPV_FORMAT_NODE: c_int = 6;
pub const MPV_FORMAT_NODE_ARRAY: c_int = 7;
pub const MPV_FORMAT_NODE_MAP: c_int = 8;
pub const MPV_FORMAT_BYTE_ARRAY: c_int = 9;

// `enum mpv_event_id`
pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_LOG_MESSAGE: c_int = 2;
pub const MPV_EVENT_GET_PROPERTY_REPLY: c_int = 3;
pub const MPV_EVENT_SET_PROPERTY_REPLY: c_int = 4;
pub const MPV_EVENT_COMMAND_REPLY: c_int = 5;
pub const MPV_EVENT_START_FILE: c_int = 6;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_IDLE: c_int = 11;
pub const MPV_EVENT_TICK: c_int = 14;
pub const MPV_EVENT_CLIENT_MESSAGE: c_int = 16;
pub const MPV_EVENT_VIDEO_RECONFIG: c_int = 17;
pub const MPV_EVENT_AUDIO_RECONFIG: c_int = 18;
pub const MPV_EVENT_SEEK: c_int = 20;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;
pub const MPV_EVENT_QUEUE_OVERFLOW: c_int = 24;
pub const MPV_EVENT_HOOK: c_int = 25;

// `enum mpv_end_file_reason`
pub const MPV_END_FILE_REASON_EOF: c_int = 0;
pub const MPV_END_FILE_REASON_STOP: c_int = 2;
pub const MPV_END_FILE_REASON_QUIT: c_int = 3;
pub const MPV_END_FILE_REASON_ERROR: c_int = 4;
pub const MPV_END_FILE_REASON_REDIRECT: c_int = 5;

/// Opaque client context handle (`typedef struct mpv_handle mpv_handle`).
#[repr(C)]
pub struct MpvHandle {
    _private: [u8; 0],
}

/// `typedef struct mpv_event_property`
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventProperty {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

/// `typedef struct mpv_event_log_message`
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventLogMessage {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

/// `typedef struct mpv_event_start_file`
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventStartFile {
    pub playlist_entry_id: i64,
}

/// `typedef struct mpv_event_end_file`
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventEndFile {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

/// `typedef struct mpv_event`
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

type FnMpvCreate = unsafe extern "C" fn() -> *mut MpvHandle;
type FnMpvInitialize = unsafe extern "C" fn(*mut MpvHandle) -> c_int;
type FnMpvTerminateDestroy = unsafe extern "C" fn(*mut MpvHandle);
type FnMpvSetOptionString = unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnMpvSetPropertyString =
    unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnMpvCommand = unsafe extern "C" fn(*mut MpvHandle, *const *const c_char) -> c_int;
type FnMpvGetPropertyString = unsafe extern "C" fn(*mut MpvHandle, *const c_char) -> *mut c_char;
type FnMpvFree = unsafe extern "C" fn(*mut c_void);
type FnMpvObserveProperty =
    unsafe extern "C" fn(*mut MpvHandle, u64, *const c_char, c_int) -> c_int;
type FnMpvWaitEvent = unsafe extern "C" fn(*mut MpvHandle, f64) -> *mut MpvEvent;
type FnMpvWakeup = unsafe extern "C" fn(*mut MpvHandle);
type FnMpvRequestLogMessages = unsafe extern "C" fn(*mut MpvHandle, *const c_char) -> c_int;
type FnMpvErrorString = unsafe extern "C" fn(c_int) -> *const c_char;
type FnMpvClientApiVersion = unsafe extern "C" fn() -> c_ulong;

/// Errors returned by `jellyx-mpv`.
#[derive(Debug, Error)]
pub enum MpvError {
    #[error("libmpv library not found (tried: {tried})")]
    LibraryNotFound { tried: String },

    #[error("failed to load libmpv symbol '{symbol}': {message}")]
    SymbolLoadFailed { symbol: String, message: String },

    #[error("mpv_create() returned null (check memory and LC_NUMERIC=C)")]
    CreateFailed,

    #[error("libmpv API error ({code}): {message}")]
    ApiError { code: c_int, message: String },

    #[error("invalid C string argument: {0}")]
    InvalidString(#[from] std::ffi::NulError),

    #[error("mpv backend is not initialized")]
    NotInitialized,

    #[error("mpv controller has been disposed")]
    Disposed,
}

/// Dynamically loaded `libmpv` library and resolved C API symbols.
///
/// The underlying `Arc<Library>` keeps the shared object mapped for as long as
/// any clone of `MpvLibrary` exists.
#[derive(Clone)]
pub struct MpvLibrary {
    _lib: Arc<Library>,
    loaded_from: String,
    mpv_create: FnMpvCreate,
    mpv_initialize: FnMpvInitialize,
    mpv_terminate_destroy: FnMpvTerminateDestroy,
    mpv_set_option_string: FnMpvSetOptionString,
    mpv_set_property_string: FnMpvSetPropertyString,
    mpv_command: FnMpvCommand,
    mpv_get_property_string: FnMpvGetPropertyString,
    mpv_free: FnMpvFree,
    mpv_observe_property: FnMpvObserveProperty,
    mpv_wait_event: FnMpvWaitEvent,
    mpv_wakeup: FnMpvWakeup,
    mpv_request_log_messages: Option<FnMpvRequestLogMessages>,
    mpv_error_string: Option<FnMpvErrorString>,
    mpv_client_api_version: Option<FnMpvClientApiVersion>,
}

// `libloading::Library` is Send+Sync and function pointers are immutable static code addresses.
unsafe impl Send for MpvLibrary {}
unsafe impl Sync for MpvLibrary {}

impl std::fmt::Debug for MpvLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpvLibrary")
            .field("loaded_from", &self.loaded_from)
            .field("api_version", &self.client_api_version())
            .finish()
    }
}

/// Platform-specific search order for `libmpv`.
pub fn default_library_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                candidates.push(exe_dir.join("libmpv-2.dll"));
                candidates.push(exe_dir.join("mpv-2.dll"));
            }
        }
        candidates.push(PathBuf::from("libmpv-2.dll"));
        candidates.push(PathBuf::from("mpv-2.dll"));
        candidates
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("libmpv.2.dylib"),
            PathBuf::from("libmpv.dylib"),
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        vec![
            PathBuf::from("libmpv.so.2"),
            PathBuf::from("libmpv.so"),
        ]
    }
}

/// Returns `true` if a compatible `libmpv` shared library can be loaded at runtime.
pub fn is_libmpv_available() -> bool {
    MpvLibrary::load().is_ok()
}

macro_rules! load_sym {
    ($lib:expr, $name:literal, $ty:ty) => {{
        let sym: libloading::Symbol<'_, $ty> = unsafe {
            $lib.get($name).map_err(|e| MpvError::SymbolLoadFailed {
                symbol: String::from_utf8_lossy($name).trim_end_matches('\0').to_string(),
                message: e.to_string(),
            })?
        };
        *sym
    }};
}

/// Ensure `LC_NUMERIC` is set to `"C"` before calling `mpv_create()`.
///
/// Toolkits such as GTK (`gtk_init()`) call `setlocale(LC_ALL, "")`, which can
/// switch `LC_NUMERIC` away from `"C"` and cause `mpv_create()` to return null.
#[cfg(unix)]
pub fn ensure_c_numeric_locale() {
    unsafe {
        libc::setlocale(libc::LC_NUMERIC, b"C\0".as_ptr() as *const c_char);
    }
}

#[cfg(not(unix))]
pub fn ensure_c_numeric_locale() {}

impl MpvLibrary {
    /// Load `libmpv` using the platform default candidate search order.
    pub fn load() -> Result<Self, MpvError> {
        let candidates = default_library_candidates();
        Self::load_from_candidates(&candidates)
    }

    /// Load `libmpv` from the first candidate path/soname that succeeds.
    pub fn load_from_candidates(candidates: &[PathBuf]) -> Result<Self, MpvError> {
        let mut loaded = None;
        for candidate in candidates {
            let open_res = unsafe { Library::new(candidate) };
            if let Ok(lib) = open_res {
                loaded = Some((lib, candidate.display().to_string()));
                break;
            }
        }

        let (lib, loaded_from) = loaded.ok_or_else(|| MpvError::LibraryNotFound {
            tried: candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        })?;

        let mpv_create = load_sym!(lib, b"mpv_create\0", FnMpvCreate);
        let mpv_initialize = load_sym!(lib, b"mpv_initialize\0", FnMpvInitialize);
        let mpv_terminate_destroy =
            load_sym!(lib, b"mpv_terminate_destroy\0", FnMpvTerminateDestroy);
        let mpv_set_option_string =
            load_sym!(lib, b"mpv_set_option_string\0", FnMpvSetOptionString);
        let mpv_set_property_string =
            load_sym!(lib, b"mpv_set_property_string\0", FnMpvSetPropertyString);
        let mpv_command = load_sym!(lib, b"mpv_command\0", FnMpvCommand);
        let mpv_get_property_string =
            load_sym!(lib, b"mpv_get_property_string\0", FnMpvGetPropertyString);
        let mpv_free = load_sym!(lib, b"mpv_free\0", FnMpvFree);
        let mpv_observe_property =
            load_sym!(lib, b"mpv_observe_property\0", FnMpvObserveProperty);
        let mpv_wait_event = load_sym!(lib, b"mpv_wait_event\0", FnMpvWaitEvent);
        let mpv_wakeup = load_sym!(lib, b"mpv_wakeup\0", FnMpvWakeup);

        let mpv_request_log_messages = unsafe {
            lib.get::<FnMpvRequestLogMessages>(b"mpv_request_log_messages\0")
                .ok()
                .map(|s| *s)
        };
        let mpv_error_string = unsafe {
            lib.get::<FnMpvErrorString>(b"mpv_error_string\0")
                .ok()
                .map(|s| *s)
        };
        let mpv_client_api_version = unsafe {
            lib.get::<FnMpvClientApiVersion>(b"mpv_client_api_version\0")
                .ok()
                .map(|s| *s)
        };

        Ok(Self {
            _lib: Arc::new(lib),
            loaded_from,
            mpv_create,
            mpv_initialize,
            mpv_terminate_destroy,
            mpv_set_option_string,
            mpv_set_property_string,
            mpv_command,
            mpv_get_property_string,
            mpv_free,
            mpv_observe_property,
            mpv_wait_event,
            mpv_wakeup,
            mpv_request_log_messages,
            mpv_error_string,
            mpv_client_api_version,
        })
    }

    pub fn loaded_from(&self) -> &str {
        &self.loaded_from
    }

    pub fn client_api_version(&self) -> Option<c_ulong> {
        self.mpv_client_api_version
            .map(|f| unsafe { f() })
    }

    pub fn error_string(&self, code: c_int) -> String {
        if let Some(f) = self.mpv_error_string {
            let ptr = unsafe { f(code) };
            if !ptr.is_null() {
                return unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned();
            }
        }
        format!("mpv error {code}")
    }

    fn check_err(&self, code: c_int) -> Result<(), MpvError> {
        if code >= MPV_ERROR_SUCCESS {
            Ok(())
        } else {
            Err(MpvError::ApiError {
                code,
                message: self.error_string(code),
            })
        }
    }

    pub fn create(&self) -> Result<*mut MpvHandle, MpvError> {
        ensure_c_numeric_locale();
        let handle = unsafe { (self.mpv_create)() };
        if handle.is_null() {
            Err(MpvError::CreateFailed)
        } else {
            Ok(handle)
        }
    }

    /// # Safety
    /// `ctx` must be a valid, uninitialized handle returned by `create()`.
    pub unsafe fn initialize(&self, ctx: *mut MpvHandle) -> Result<(), MpvError> {
        let code = (self.mpv_initialize)(ctx);
        self.check_err(code)
    }

    /// # Safety
    /// `ctx` must be a valid handle owned exclusively by the caller; no other
    /// thread may call into `libmpv` with `ctx` after this begins.
    pub unsafe fn terminate_destroy(&self, ctx: *mut MpvHandle) {
        if !ctx.is_null() {
            (self.mpv_terminate_destroy)(ctx);
        }
    }

    /// # Safety
    /// `ctx` must be a valid handle.
    pub unsafe fn set_option_string(
        &self,
        ctx: *mut MpvHandle,
        name: &str,
        value: &str,
    ) -> Result<(), MpvError> {
        let c_name = CString::new(name)?;
        let c_val = CString::new(value)?;
        let code = (self.mpv_set_option_string)(ctx, c_name.as_ptr(), c_val.as_ptr());
        self.check_err(code)
    }

    /// # Safety
    /// `ctx` must be a valid handle.
    pub unsafe fn set_property_string(
        &self,
        ctx: *mut MpvHandle,
        name: &str,
        value: &str,
    ) -> Result<(), MpvError> {
        let c_name = CString::new(name)?;
        let c_val = CString::new(value)?;
        let code = (self.mpv_set_property_string)(ctx, c_name.as_ptr(), c_val.as_ptr());
        self.check_err(code)
    }

    /// # Safety
    /// `ctx` must be a valid, initialized handle.
    pub unsafe fn command(&self, ctx: *mut MpvHandle, args: &[&str]) -> Result<(), MpvError> {
        let c_args: Vec<CString> = args
            .iter()
            .map(|a| CString::new(*a))
            .collect::<Result<_, _>>()?;
        let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        let code = (self.mpv_command)(ctx, ptrs.as_ptr());
        self.check_err(code)
    }

    /// # Safety
    /// `ctx` must be a valid, initialized handle.
    pub unsafe fn get_property_string(&self, ctx: *mut MpvHandle, name: &str) -> Option<String> {
        let c_name = CString::new(name).ok()?;
        let ptr = (self.mpv_get_property_string)(ctx, c_name.as_ptr());
        if ptr.is_null() {
            return None;
        }
        let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        (self.mpv_free)(ptr as *mut c_void);
        Some(s)
    }

    /// # Safety
    /// `ctx` must be a valid handle.
    pub unsafe fn observe_property(
        &self,
        ctx: *mut MpvHandle,
        reply_userdata: u64,
        name: &str,
        format: c_int,
    ) -> Result<(), MpvError> {
        let c_name = CString::new(name)?;
        let code = (self.mpv_observe_property)(ctx, reply_userdata, c_name.as_ptr(), format);
        self.check_err(code)
    }

    /// # Safety
    /// `ctx` must be a valid handle, and only one thread may call `wait_event`
    /// concurrently on the same `ctx`.
    pub unsafe fn wait_event(&self, ctx: *mut MpvHandle, timeout_sec: f64) -> *mut MpvEvent {
        (self.mpv_wait_event)(ctx, timeout_sec)
    }

    /// # Safety
    /// `ctx` must be a valid handle.
    pub unsafe fn wakeup(&self, ctx: *mut MpvHandle) {
        (self.mpv_wakeup)(ctx);
    }

    /// # Safety
    /// `ctx` must be a valid handle.
    pub unsafe fn request_log_messages(
        &self,
        ctx: *mut MpvHandle,
        min_level: &str,
    ) -> Result<(), MpvError> {
        if let Some(f) = self.mpv_request_log_messages {
            let c_level = CString::new(min_level)?;
            let code = f(ctx, c_level.as_ptr());
            self.check_err(code)
        } else {
            Ok(())
        }
    }
}
