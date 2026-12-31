use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use jellyx_core::FileKeyValueStore;
use parking_lot::Mutex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tracing::field::{Field, Visit};
use tracing::{warn, Event, Subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;
use uuid::Uuid;

const EVENTS_PATH: &str = "/v1/events";
const KEY_BLOCKED_UNTIL_MS: &str = "telemetry_blocked_until_ms";
const CIRCUIT_BREAKER_COOLDOWN_MS: u64 = 30 * 60 * 1000;
const RING_BUFFER_CAPACITY: usize = 150;
const PENDING_CRASH_REL_PATH: &str = "telemetry/pending-crash.json";
const CRASH_SEND_TIMEOUT_MS: u64 = 2_500;
const MAX_LOG_LINE_LEN: usize = 2_000;

fn current_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn current_time_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn to_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    to_lower_hex(&digest)
}

pub fn build_canonical(
    method: &str,
    path: &str,
    timestamp_sec: i64,
    nonce: &str,
    body_sha256_hex: &str,
) -> String {
    format!("{method}\n{path}\n{timestamp_sec}\n{nonce}\n{body_sha256_hex}")
}

/// Pure-Rust RFC 2104 HMAC-SHA256 using `sha2::Sha256`.
pub fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        key_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    to_lower_hex(&outer.finalize())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedTelemetryHeaders {
    pub timestamp_sec: i64,
    pub nonce: String,
    pub signature_hex: String,
    pub body_sha256_hex: String,
}

pub fn sign_request(
    method: &str,
    path: &str,
    body: &[u8],
    secret: &str,
    timestamp_sec: i64,
    nonce: &str,
) -> SignedTelemetryHeaders {
    let body_sha256_hex = sha256_hex(body);
    let canonical = build_canonical(method, path, timestamp_sec, nonce, &body_sha256_hex);
    let signature_hex = hmac_sha256_hex(secret.as_bytes(), canonical.as_bytes());
    SignedTelemetryHeaders {
        timestamp_sec,
        nonce: nonce.to_string(),
        signature_hex,
        body_sha256_hex,
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn eq_ignore_ascii(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack.len() == needle_lower.len()
        && haystack
            .iter()
            .zip(needle_lower.iter())
            .all(|(h, n)| h.to_ascii_lowercase() == *n)
}

fn starts_with_ignore_ascii(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack.len() >= needle_lower.len() && eq_ignore_ascii(&haystack[..needle_lower.len()], needle_lower)
}

fn sanitize_json_secrets(input: &str) -> String {
    const KEYS: [&[u8]; 8] = [
        b"api_key",
        b"apikey",
        b"token",
        b"password",
        b"secret",
        b"x-emby-token",
        b"authorization",
        b"x-jellyxtv-signature",
    ];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut matched = false;
            for key in KEYS {
                let start = i + 1;
                let end = start + key.len();
                if end < bytes.len() && bytes[end] == b'"' && eq_ignore_ascii(&bytes[start..end], key)
                {
                    let mut p = end + 1;
                    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p < bytes.len() && bytes[p] == b':' {
                        p += 1;
                        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < bytes.len() && bytes[p] == b'"' {
                            out.push_str(&input[i..=p]);
                            out.push_str("[REDACTED]\"");
                            p += 1;
                            while p < bytes.len() && bytes[p] != b'"' {
                                if bytes[p] == b'\\' && p + 1 < bytes.len() {
                                    p += 2;
                                } else {
                                    p += 1;
                                }
                            }
                            i = if p < bytes.len() { p + 1 } else { p };
                            matched = true;
                            break;
                        }
                    }
                }
            }
            if matched {
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn sanitize_query_secrets(input: &str) -> String {
    const PARAMS: [&[u8]; 5] = [b"api_key", b"apikey", b"x-emby-token", b"token", b"password"];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'?' || bytes[i] == b'&' {
            let mut matched = false;
            for param in PARAMS {
                let start = i + 1;
                let end = start + param.len();
                if end < bytes.len() && bytes[end] == b'=' && eq_ignore_ascii(&bytes[start..end], param)
                {
                    out.push_str(&input[i..=end]);
                    out.push_str("[REDACTED]");
                    let mut p = end + 1;
                    while p < bytes.len() && bytes[p] != b'&' && !bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    i = p;
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn sanitize_header_secrets(input: &str) -> String {
    const HEADERS: [&[u8]; 5] = [
        b"x-emby-token",
        b"authorization",
        b"x-jellyxtv-signature",
        b"x-jellyxtv-secret",
        b"x-mediabrowser-token",
    ];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        let prev_is_word = i > 0 && is_word_byte(bytes[i - 1]);
        if !prev_is_word {
            let mut matched = false;
            for hdr in HEADERS {
                let end = i + hdr.len();
                if end <= bytes.len()
                    && eq_ignore_ascii(&bytes[i..end], hdr)
                    && (end == bytes.len() || !is_word_byte(bytes[end]))
                {
                    let mut p = end;
                    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if p < bytes.len() && (bytes[p] == b':' || bytes[p] == b'=') {
                        p += 1;
                        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                            p += 1;
                        }
                        if p < bytes.len() {
                            out.push_str(&input[i..p]);
                            out.push_str("[REDACTED]");
                            if bytes[p] == b'"' || bytes[p] == b'\'' {
                                let quote = bytes[p];
                                p += 1;
                                while p < bytes.len() && bytes[p] != quote {
                                    p += 1;
                                }
                                if p < bytes.len() {
                                    p += 1;
                                }
                            } else {
                                // Handle "Bearer <val>", "Basic <val>", "Token <val>"
                                for scheme in [&b"bearer"[..], &b"basic"[..], &b"token"[..]] {
                                    if starts_with_ignore_ascii(&bytes[p..], scheme)
                                        && bytes
                                            .get(p + scheme.len())
                                            .is_some_and(|b| b.is_ascii_whitespace())
                                    {
                                        p += scheme.len();
                                        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                                            p += 1;
                                        }
                                        break;
                                    }
                                }
                                while p < bytes.len()
                                    && !bytes[p].is_ascii_whitespace()
                                    && bytes[p] != b','
                                    && bytes[p] != b';'
                                {
                                    p += 1;
                                }
                            }
                            i = p;
                            matched = true;
                            break;
                        }
                    }
                }
            }
            if matched {
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Redacts auth headers, query tokens, and secret JSON fields matching Kotlin `DebugLogSanitizer`.
pub fn sanitize_log_text(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let out = sanitize_json_secrets(input);
    let out = sanitize_query_secrets(&out);
    sanitize_header_secrets(&out)
}

pub struct SanitizedRingLogBuffer {
    capacity: usize,
    inner: Mutex<VecDeque<String>>,
}

impl SanitizedRingLogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(VecDeque::with_capacity(capacity.max(1))),
        }
    }

    pub fn append(&self, entry: &str) {
        if entry.trim().is_empty() {
            return;
        }
        let mut deque = self.inner.lock();
        for raw_line in entry.split('\n') {
            let trimmed = raw_line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            let bounded = if trimmed.chars().count() > MAX_LOG_LINE_LEN {
                let mut s: String = trimmed.chars().take(MAX_LOG_LINE_LEN).collect();
                s.push_str("...");
                s
            } else {
                trimmed.to_string()
            };
            let sanitized = sanitize_log_text(&bounded);
            if deque.len() >= self.capacity {
                deque.pop_front();
            }
            deque.push_back(sanitized);
        }
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.inner.lock().iter().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        self.inner.lock().clear();
    }
}

struct EventMessageVisitor {
    message: Option<String>,
    fields: Vec<String>,
}

impl EventMessageVisitor {
    fn new() -> Self {
        Self {
            message: None,
            fields: Vec::new(),
        }
    }
}

impl Visit for EventMessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.fields.push(format!("{}={value:?}", field.name()));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields.push(format!("{}={value}", field.name()));
        }
    }
}

/// `tracing_subscriber` layer capturing sanitized logs into the shared ring buffer.
pub struct TelemetryLogLayer {
    buffer: Arc<SanitizedRingLogBuffer>,
}

impl TelemetryLogLayer {
    pub fn new(buffer: Arc<SanitizedRingLogBuffer>) -> Self {
        Self { buffer }
    }
}

impl<S: Subscriber> Layer<S> for TelemetryLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let level = match *meta.level() {
            tracing::Level::TRACE => "V",
            tracing::Level::DEBUG => "D",
            tracing::Level::INFO => "I",
            tracing::Level::WARN => "W",
            tracing::Level::ERROR => "E",
        };
        let mut visitor = EventMessageVisitor::new();
        event.record(&mut visitor);

        let ts = Utc::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let target = meta.target();
        let mut msg = visitor.message.unwrap_or_default();
        if !visitor.fields.is_empty() {
            if !msg.is_empty() {
                msg.push(' ');
            }
            msg.push_str(&visitor.fields.join(" "));
        }
        self.buffer.append(&format!("{ts} {level}/{target}: {msg}"));
    }
}

pub struct TelemetryCircuitBreaker {
    cooldown_ms: u64,
    blocked_until_ms: AtomicU64,
    save_fn: Box<dyn Fn(u64) + Send + Sync>,
}

impl TelemetryCircuitBreaker {
    pub fn new(
        cooldown_ms: u64,
        load_blocked_until_ms: impl FnOnce() -> u64,
        save_blocked_until_ms: impl Fn(u64) + Send + Sync + 'static,
    ) -> Self {
        let initial = load_blocked_until_ms();
        Self {
            cooldown_ms,
            blocked_until_ms: AtomicU64::new(initial),
            save_fn: Box::new(save_blocked_until_ms),
        }
    }

    pub fn persistent(store: Arc<FileKeyValueStore>) -> Self {
        let load_store = Arc::clone(&store);
        let save_store = store;
        Self::new(
            CIRCUIT_BREAKER_COOLDOWN_MS,
            move || {
                load_store
                    .get_string(KEY_BLOCKED_UNTIL_MS)
                    .ok()
                    .flatten()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0)
            },
            move |until| {
                let _ = save_store.set_string(KEY_BLOCKED_UNTIL_MS, &until.to_string(), None);
            },
        )
    }

    pub fn is_open(&self) -> bool {
        self.is_open_at(current_time_ms())
    }

    pub fn is_open_at(&self, now_ms: u64) -> bool {
        now_ms < self.blocked_until_ms.load(Ordering::SeqCst)
    }

    pub fn remaining_cooldown_ms(&self) -> u64 {
        self.remaining_cooldown_ms_at(current_time_ms())
    }

    pub fn remaining_cooldown_ms_at(&self, now_ms: u64) -> u64 {
        self.blocked_until_ms
            .load(Ordering::SeqCst)
            .saturating_sub(now_ms)
    }

    pub fn remaining_minutes(&self) -> u64 {
        let rem = self.remaining_cooldown_ms();
        if rem == 0 {
            0
        } else {
            ((rem + 59_999) / 60_000).max(1)
        }
    }

    pub fn trip_on_auth_failure(&self) {
        self.trip_on_auth_failure_at(current_time_ms());
    }

    pub fn trip_on_auth_failure_at(&self, now_ms: u64) {
        let until = now_ms.saturating_add(self.cooldown_ms);
        self.blocked_until_ms.store(until, Ordering::SeqCst);
        (self.save_fn)(until);
    }

    #[allow(dead_code)]
    pub fn reset(&self) {
        self.blocked_until_ms.store(0, Ordering::SeqCst);
        (self.save_fn)(0);
    }
}

#[derive(Debug, Clone)]
pub struct DebugTelemetryConfig {
    pub enabled: bool,
    pub base_url: String,
    pub key_id: String,
    pub secret: String,
    pub platform: String,
    pub is_tv: bool,
    pub app_version: String,
}

impl DebugTelemetryConfig {
    pub fn from_env() -> Self {
        let env_or_build = |name: &str, built: Option<&str>| -> String {
            if let Ok(v) = std::env::var(name) {
                let t = v.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
            built.map(str::trim).unwrap_or("").to_string()
        };

        let enabled_raw = env_or_build(
            "JELLYXTV_DEBUG_TELEMETRY_ENABLED",
            option_env!("JELLYXTV_DEBUG_TELEMETRY_ENABLED"),
        );
        let base_url = env_or_build(
            "JELLYXTV_DEBUG_TELEMETRY_URL",
            option_env!("JELLYXTV_DEBUG_TELEMETRY_URL"),
        );
        let key_id = env_or_build(
            "JELLYXTV_DEBUG_KEY_ID",
            option_env!("JELLYXTV_DEBUG_KEY_ID"),
        );
        let secret = env_or_build(
            "JELLYXTV_DEBUG_SECRET",
            option_env!("JELLYXTV_DEBUG_SECRET"),
        );

        let enabled_lower = enabled_raw.to_ascii_lowercase();
        let enabled = if matches!(enabled_lower.as_str(), "1" | "true" | "yes") {
            true
        } else if matches!(enabled_lower.as_str(), "0" | "false" | "no") {
            false
        } else {
            cfg!(debug_assertions)
                && !base_url.is_empty()
                && !key_id.is_empty()
                && !secret.is_empty()
        };

        Self {
            enabled,
            base_url,
            key_id,
            secret,
            platform: format!("{}-desktop", std::env::consts::OS),
            is_tv: false,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    pub fn has_credentials(&self) -> bool {
        !self.base_url.trim().is_empty()
            && !self.key_id.trim().is_empty()
            && !self.secret.trim().is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryPlaybackContext {
    pub item_id: Option<String>,
    pub item_name: Option<String>,
    pub play_method: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    #[serde(default)]
    pub is_dolby_vision: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryErrorContext {
    pub code: String,
    pub message: String,
    pub domain: String,
    pub http_status: Option<u16>,
    #[serde(default)]
    pub is_fatal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ManualReportResult {
    Sent,
    IgnoredByAllowlist,
    Disabled,
    MissingCredentials,
    CircuitBreakerOpen {
        #[serde(rename = "remainingMinutes")]
        remaining_minutes: u64,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryStatus {
    pub enabled: bool,
    pub configured: bool,
    pub base_url_present: bool,
    pub key_id_present: bool,
    pub secret_present: bool,
    pub circuit_breaker_open: bool,
    pub remaining_cooldown_minutes: u64,
    pub platform: String,
    pub app_version: String,
    pub device_id: String,
    pub buffered_log_lines: usize,
    pub authenticated_ping_sent: bool,
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn desktop_device_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| format!("JellyXTV-{}", std::env::consts::OS))
}

#[allow(clippy::too_many_arguments)]
pub fn build_event_payload_json(
    config: &DebugTelemetryConfig,
    device_id: &str,
    username: Option<&str>,
    severity: &str,
    event_type: &str,
    playback: Option<&TelemetryPlaybackContext>,
    error: Option<&TelemetryErrorContext>,
    client_logs: &[String],
    stacktrace: Option<&str>,
    event_id: Option<&str>,
    timestamp_utc: Option<&str>,
    device_name: Option<&str>,
) -> String {
    let evt_id = event_id
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let ts_utc = timestamp_utc
        .map(str::to_string)
        .unwrap_or_else(|| Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string());
    let dev_name = device_name
        .map(str::to_string)
        .unwrap_or_else(desktop_device_name);
    let resolved_user = username
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");

    let start_idx = client_logs.len().saturating_sub(RING_BUFFER_CAPACITY);
    let sanitized_logs: Vec<String> = client_logs[start_idx..]
        .iter()
        .map(|l| sanitize_log_text(l))
        .collect();

    let mut root = json!({
        "schema_version": "1.0",
        "event_id": evt_id,
        "timestamp_utc": ts_utc,
        "severity": severity,
        "event_type": event_type,
        "app": {
            "name": "JellyXTV",
            "version": config.app_version,
            "platform": config.platform,
            "debug_build": cfg!(debug_assertions),
            "channel": if cfg!(debug_assertions) { "debug" } else { "release" },
        },
        "device": {
            "device_id": device_id,
            "device_name": dev_name,
            "model": std::env::consts::ARCH,
            "os": std::env::consts::OS,
            "os_version": std::env::consts::FAMILY,
            "is_tv": config.is_tv,
        },
        "user": {
            "username": resolved_user,
        },
        "client_logs": sanitized_logs,
    });

    if let Some(pb) = playback {
        let mut pb_obj = serde_json::Map::new();
        if let Some(ref v) = pb.item_id {
            pb_obj.insert("item_id".into(), json!(v));
        }
        if let Some(ref v) = pb.item_name {
            pb_obj.insert("item_name".into(), json!(truncate_chars(v, 256)));
        }
        if let Some(ref v) = pb.play_method {
            pb_obj.insert("play_method".into(), json!(v));
        }
        if let Some(ref v) = pb.video_codec {
            pb_obj.insert("video_codec".into(), json!(v));
        }
        if let Some(ref v) = pb.audio_codec {
            pb_obj.insert("audio_codec".into(), json!(v));
        }
        pb_obj.insert("is_dolby_vision".into(), json!(pb.is_dolby_vision));
        root["playback"] = Value::Object(pb_obj);
    }

    if let Some(err) = error {
        let mut err_obj = serde_json::Map::new();
        err_obj.insert("code".into(), json!(err.code));
        let clean_msg = truncate_chars(&sanitize_log_text(&err.message), 2048);
        err_obj.insert("message".into(), json!(clean_msg));
        err_obj.insert("domain".into(), json!(err.domain));
        if let Some(status) = err.http_status {
            if (100..=599).contains(&status) {
                err_obj.insert("http_status".into(), json!(status));
            }
        }
        err_obj.insert("is_fatal".into(), json!(err.is_fatal));
        root["error"] = Value::Object(err_obj);
    }

    if let Some(st) = stacktrace {
        if !st.trim().is_empty() {
            root["stacktrace"] = json!(sanitize_log_text(st));
        }
    }

    root.to_string()
}

pub struct DebugTelemetry {
    config: DebugTelemetryConfig,
    device_id: String,
    http: Client,
    circuit_breaker: TelemetryCircuitBreaker,
    ring_buffer: Arc<SanitizedRingLogBuffer>,
    username_provider: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    last_known_username: Mutex<Option<String>>,
    authenticated_ping_sent: AtomicBool,
    pending_crash_path: PathBuf,
}

impl DebugTelemetry {
    pub fn new(
        config: DebugTelemetryConfig,
        store: Arc<FileKeyValueStore>,
        raw_device_id: &str,
        username_provider: Arc<dyn Fn() -> Option<String> + Send + Sync>,
        ring_buffer: Arc<SanitizedRingLogBuffer>,
    ) -> Self {
        let hashed_id: String = sha256_hex(raw_device_id.as_bytes())
            .chars()
            .take(24)
            .collect();
        let pending_crash_path = store
            .path()
            .parent()
            .map(|p| p.join(PENDING_CRASH_REL_PATH))
            .unwrap_or_else(|| PathBuf::from(PENDING_CRASH_REL_PATH));
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            config,
            device_id: hashed_id,
            http,
            circuit_breaker: TelemetryCircuitBreaker::persistent(store),
            ring_buffer,
            username_provider,
            last_known_username: Mutex::new(None),
            authenticated_ping_sent: AtomicBool::new(false),
            pending_crash_path,
        }
    }

    pub fn status(&self) -> TelemetryStatus {
        let breaker_open = self.circuit_breaker.is_open();
        TelemetryStatus {
            enabled: self.config.enabled,
            configured: self.config.has_credentials(),
            base_url_present: !self.config.base_url.trim().is_empty(),
            key_id_present: !self.config.key_id.trim().is_empty(),
            secret_present: !self.config.secret.trim().is_empty(),
            circuit_breaker_open: breaker_open,
            remaining_cooldown_minutes: self.circuit_breaker.remaining_minutes(),
            platform: self.config.platform.clone(),
            app_version: self.config.app_version.clone(),
            device_id: self.device_id.clone(),
            buffered_log_lines: self.ring_buffer.len(),
            authenticated_ping_sent: self.authenticated_ping_sent.load(Ordering::SeqCst),
        }
    }

    fn resolve_username(&self) -> Option<String> {
        let resolved = (self.username_provider)()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(ref u) = resolved {
            *self.last_known_username.lock() = Some(u.clone());
        }
        resolved.or_else(|| self.last_known_username.lock().clone())
    }

    pub async fn post_event(&self, payload_json: &str) -> ManualReportResult {
        if !self.config.enabled {
            return ManualReportResult::Disabled;
        }
        if !self.config.has_credentials() {
            warn!(
                base_url_present = !self.config.base_url.trim().is_empty(),
                key_id_present = !self.config.key_id.trim().is_empty(),
                secret_present = !self.config.secret.trim().is_empty(),
                "Telemetry skipped: missing credentials"
            );
            return ManualReportResult::MissingCredentials;
        }
        if self.circuit_breaker.is_open() {
            let mins = self.circuit_breaker.remaining_minutes().max(1);
            warn!(remaining_minutes = mins, "Telemetry skipped: circuit breaker open");
            return ManualReportResult::CircuitBreakerOpen {
                remaining_minutes: mins,
            };
        }

        post_event_raw(&self.http, &self.config, payload_json, &self.circuit_breaker).await
    }

    pub fn send_session_start(self: &Arc<Self>) {
        if !self.config.enabled {
            return;
        }
        let this = Arc::clone(self);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                this.flush_pending_crash().await;
                let username = this.resolve_username();
                let payload = build_event_payload_json(
                    &this.config,
                    &this.device_id,
                    username.as_deref(),
                    "INFO",
                    "debug_session_start",
                    None,
                    None,
                    &[format!(
                        "debug_session_start platform={} version={} isTv={}",
                        this.config.platform, this.config.app_version, this.config.is_tv
                    )],
                    None,
                    None,
                    None,
                    None,
                );
                let result = this.post_event(&payload).await;
                if let Some(ref u) = username {
                    if !u.eq_ignore_ascii_case("unknown")
                        && matches!(
                            result,
                            ManualReportResult::Sent | ManualReportResult::IgnoredByAllowlist
                        )
                    {
                        this.authenticated_ping_sent.store(true, Ordering::SeqCst);
                    }
                }
            });
        }
    }

    pub fn notify_user_authenticated(self: &Arc<Self>) {
        if !self.config.enabled || self.authenticated_ping_sent.load(Ordering::SeqCst) {
            return;
        }
        let this = Arc::clone(self);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let Some(username) = this.resolve_username() else {
                    return;
                };
                if username.eq_ignore_ascii_case("unknown") {
                    return;
                }
                if this.authenticated_ping_sent.swap(true, Ordering::SeqCst) {
                    return;
                }
                let payload = build_event_payload_json(
                    &this.config,
                    &this.device_id,
                    Some(&username),
                    "INFO",
                    "debug_session_start",
                    None,
                    None,
                    &[format!(
                        "debug_session_start platform={} version={} isTv={}",
                        this.config.platform, this.config.app_version, this.config.is_tv
                    )],
                    None,
                    None,
                    None,
                    None,
                );
                let result = this.post_event(&payload).await;
                if !matches!(
                    result,
                    ManualReportResult::Sent | ManualReportResult::IgnoredByAllowlist
                ) {
                    this.authenticated_ping_sent.store(false, Ordering::SeqCst);
                }
            });
        }
    }

    pub fn report_playback_error(
        self: &Arc<Self>,
        playback: Option<TelemetryPlaybackContext>,
        error: TelemetryErrorContext,
        stacktrace: Option<String>,
    ) {
        if !self.config.enabled {
            return;
        }
        let this = Arc::clone(self);
        let severity = if error.is_fatal { "FATAL" } else { "ERROR" };
        let logs = self.ring_buffer.snapshot();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let username = this.resolve_username();
                let payload = build_event_payload_json(
                    &this.config,
                    &this.device_id,
                    username.as_deref(),
                    severity,
                    "playback_error",
                    playback.as_ref(),
                    Some(&error),
                    &logs,
                    stacktrace.as_deref(),
                    None,
                    None,
                    None,
                );
                let _ = this.post_event(&payload).await;
            });
        }
    }

    pub fn report_network_error(
        self: &Arc<Self>,
        url: &str,
        error_message: &str,
        http_status: Option<u16>,
    ) {
        if !self.config.enabled {
            return;
        }
        let this = Arc::clone(self);
        let clean_url = sanitize_log_text(url);
        let clean_msg = sanitize_log_text(error_message);
        let logs = self.ring_buffer.snapshot();
        let error = TelemetryErrorContext {
            code: http_status
                .map(|s| format!("HTTP_{s}"))
                .unwrap_or_else(|| "NETWORK_ERROR".to_string()),
            message: format!("{clean_url}: {clean_msg}"),
            domain: "jellyfin_http".to_string(),
            http_status,
            is_fatal: false,
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let username = this.resolve_username();
                let payload = build_event_payload_json(
                    &this.config,
                    &this.device_id,
                    username.as_deref(),
                    "ERROR",
                    "network_error",
                    None,
                    Some(&error),
                    &logs,
                    None,
                    None,
                    None,
                    None,
                );
                let _ = this.post_event(&payload).await;
            });
        }
    }

    pub async fn send_manual_report(&self, note: Option<String>) -> ManualReportResult {
        if !self.config.enabled {
            return ManualReportResult::Disabled;
        }
        if !self.config.has_credentials() {
            return ManualReportResult::MissingCredentials;
        }
        if self.circuit_breaker.is_open() {
            return ManualReportResult::CircuitBreakerOpen {
                remaining_minutes: self.circuit_breaker.remaining_minutes().max(1),
            };
        }
        let username = self.resolve_username();
        let error = note
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .map(|message| TelemetryErrorContext {
                code: "MANUAL_REPORT".to_string(),
                message,
                domain: "app".to_string(),
                http_status: None,
                is_fatal: false,
            });
        let logs = self.ring_buffer.snapshot();
        let payload = build_event_payload_json(
            &self.config,
            &self.device_id,
            username.as_deref(),
            "INFO",
            "manual_debug_report",
            None,
            error.as_ref(),
            &logs,
            None,
            None,
            None,
            None,
        );
        self.post_event(&payload).await
    }

    pub fn persist_crash(&self, payload_json: &str) {
        if let Some(parent) = self.pending_crash_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&self.pending_crash_path, payload_json.as_bytes());
    }

    pub async fn flush_pending_crash(&self) {
        if !self.pending_crash_path.is_file() {
            return;
        }
        let Ok(payload) = fs::read_to_string(&self.pending_crash_path) else {
            return;
        };
        if payload.trim().is_empty() {
            let _ = fs::remove_file(&self.pending_crash_path);
            return;
        }
        let result = self.post_event(&payload).await;
        if matches!(
            result,
            ManualReportResult::Sent | ManualReportResult::IgnoredByAllowlist
        ) {
            let _ = fs::remove_file(&self.pending_crash_path);
        }
    }

    pub fn handle_panic(&self, message: &str, location: Option<&str>) {
        if !self.config.enabled {
            return;
        }
        let stack = location
            .map(|loc| format!("panic at {loc}: {message}"))
            .unwrap_or_else(|| format!("panic: {message}"));
        let error = TelemetryErrorContext {
            code: "RUST_PANIC".to_string(),
            message: format!("FATAL PANIC: {message}"),
            domain: "app".to_string(),
            http_status: None,
            is_fatal: true,
        };
        let username = self.last_known_username.lock().clone();
        let logs = self.ring_buffer.snapshot();
        let payload = build_event_payload_json(
            &self.config,
            &self.device_id,
            username.as_deref(),
            "FATAL",
            "app_crash",
            None,
            Some(&error),
            &logs,
            Some(&stack),
            None,
            None,
            None,
        );

        if !self.config.has_credentials() || self.circuit_breaker.is_open() {
            self.persist_crash(&payload);
            return;
        }

        let cfg = self.config.clone();
        let payload_clone = payload.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let sent = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .map(|rt| {
                    rt.block_on(async move {
                        let client = Client::builder()
                            .connect_timeout(Duration::from_millis(CRASH_SEND_TIMEOUT_MS))
                            .timeout(Duration::from_millis(CRASH_SEND_TIMEOUT_MS))
                            .build()
                            .unwrap_or_else(|_| Client::new());
                        let dummy_cb = TelemetryCircuitBreaker::new(
                            CIRCUIT_BREAKER_COOLDOWN_MS,
                            || 0,
                            |_| {},
                        );
                        let res = tokio::time::timeout(
                            Duration::from_millis(CRASH_SEND_TIMEOUT_MS),
                            post_event_raw(&client, &cfg, &payload_clone, &dummy_cb),
                        )
                        .await;
                        matches!(
                            res,
                            Ok(ManualReportResult::Sent)
                                | Ok(ManualReportResult::IgnoredByAllowlist)
                                | Ok(ManualReportResult::CircuitBreakerOpen { .. })
                        )
                    })
                })
                .unwrap_or(false);
            let _ = tx.send(sent);
        });

        let sent = rx
            .recv_timeout(Duration::from_millis(CRASH_SEND_TIMEOUT_MS))
            .unwrap_or(false);
        if !sent {
            self.persist_crash(&payload);
        }
    }
}

async fn post_event_raw(
    client: &Client,
    cfg: &DebugTelemetryConfig,
    payload_json: &str,
    circuit_breaker: &TelemetryCircuitBreaker,
) -> ManualReportResult {
    let body_bytes = payload_json.as_bytes();
    let ts_sec = current_time_sec();
    let nonce = Uuid::new_v4().to_string();
    let signed = sign_request("POST", EVENTS_PATH, body_bytes, &cfg.secret, ts_sec, &nonce);
    let url = format!("{}{EVENTS_PATH}", cfg.base_url.trim_end_matches('/'));

    let response = client
        .post(&url)
        .header("Content-Type", "application/json; charset=utf-8")
        .header("X-JellyXTV-Key-Id", cfg.key_id.trim())
        .header("X-JellyXTV-Timestamp", signed.timestamp_sec.to_string())
        .header("X-JellyXTV-Nonce", &signed.nonce)
        .header("X-JellyXTV-Signature", &signed.signature_hex)
        .body(body_bytes.to_vec())
        .send()
        .await;

    match response {
        Ok(resp) => {
            let code = resp.status().as_u16();
            match code {
                200 | 201 | 202 => {
                    let body = resp.text().await.unwrap_or_default();
                    let status = serde_json::from_str::<Value>(&body)
                        .ok()
                        .and_then(|v| {
                            v.get("status")
                                .and_then(Value::as_str)
                                .map(|s| s.eq_ignore_ascii_case("ignored"))
                        })
                        .unwrap_or(false);
                    if status {
                        ManualReportResult::IgnoredByAllowlist
                    } else {
                        ManualReportResult::Sent
                    }
                }
                401 | 403 => {
                    circuit_breaker.trip_on_auth_failure();
                    warn!(
                        status = code,
                        "Telemetry auth failed; tripping circuit breaker for 30m"
                    );
                    ManualReportResult::CircuitBreakerOpen {
                        remaining_minutes: 30,
                    }
                }
                _ => {
                    warn!(status = code, "Telemetry upload failed");
                    ManualReportResult::Failed {
                        reason: format!("HTTP {code}"),
                    }
                }
            }
        }
        Err(err) => {
            let reason = sanitize_log_text(&err.to_string());
            warn!(error = %reason, "Telemetry upload error");
            ManualReportResult::Failed { reason }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    fn test_config() -> DebugTelemetryConfig {
        DebugTelemetryConfig {
            enabled: true,
            base_url: "https://telemetry.example.invalid".to_string(),
            key_id: "key-test".to_string(),
            secret: "sec-test".to_string(),
            platform: "linux-desktop".to_string(),
            is_tv: false,
            app_version: "0.1.0".to_string(),
        }
    }

    #[test]
    fn rfc4231_hmac_sha256_vectors() {
        // Test Case 1
        let key1 = [0x0bu8; 20];
        let data1 = b"Hi There";
        assert_eq!(
            hmac_sha256_hex(&key1, data1),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );

        // Test Case 2 (Jefe)
        let key2 = b"Jefe";
        let data2 = b"what do ya want for nothing?";
        assert_eq!(
            hmac_sha256_hex(key2, data2),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn canonical_signature_parity_with_kotlin() {
        let body = br#"{"hello":"world"}"#;
        let signed = sign_request(
            "POST",
            "/v1/events",
            body,
            "test-secret",
            1_700_000_000,
            "nonce-123",
        );
        assert_eq!(signed.body_sha256_hex.len(), 64);
        assert_eq!(signed.signature_hex.len(), 64);
        let expected_canonical = format!(
            "POST\n/v1/events\n1700000000\nnonce-123\n{}",
            signed.body_sha256_hex
        );
        assert_eq!(
            signed.signature_hex,
            hmac_sha256_hex(b"test-secret", expected_canonical.as_bytes())
        );
    }

    #[test]
    fn sanitizer_redacts_headers_query_and_json_secrets() {
        let input = r#"req X-Emby-Token=secret_1 Authorization: Bearer tok_2 url=http://h/p?api_key=k3&foo=bar&token=t4 body={"password":"pw5","api_key":"k6","ok":"keep"}"#;
        let clean = sanitize_log_text(input);
        for leaked in ["secret_1", "tok_2", "k3", "t4", "pw5", "k6"] {
            assert!(!clean.contains(leaked), "leaked {leaked} in: {clean}");
        }
        assert!(clean.contains("[REDACTED]"));
        assert!(clean.contains("foo=bar"));
        assert!(clean.contains(r#""ok":"keep""#));
    }

    #[test]
    fn ring_buffer_caps_at_150_and_redacts() {
        let buf = SanitizedRingLogBuffer::new(150);
        for i in 1..=200 {
            buf.append(&format!("line-{i} X-Emby-Token=secret_{i} Authorization: Bearer tok_{i}"));
        }
        let snap = buf.snapshot();
        assert_eq!(snap.len(), 150);
        assert!(snap.first().unwrap().starts_with("line-51 "));
        assert!(snap.last().unwrap().starts_with("line-200 "));
        assert!(snap.iter().all(|l| !l.contains("secret_") && !l.contains("tok_")));
        assert!(snap.iter().all(|l| l.contains("[REDACTED]")));
    }

    #[test]
    fn circuit_breaker_trips_persists_and_expires() {
        let saved = Arc::new(AtomicU64::new(0));
        let saved_c = Arc::clone(&saved);
        let cb = TelemetryCircuitBreaker::new(
            CIRCUIT_BREAKER_COOLDOWN_MS,
            || 0,
            move |v| saved_c.store(v, Ordering::SeqCst),
        );
        assert!(!cb.is_open_at(1_000));
        cb.trip_on_auth_failure_at(1_000);
        assert_eq!(saved.load(Ordering::SeqCst), 1_000 + CIRCUIT_BREAKER_COOLDOWN_MS);
        assert!(cb.is_open_at(1_000 + 60_000));
        assert!(!cb.is_open_at(1_000 + CIRCUIT_BREAKER_COOLDOWN_MS + 1));
    }

    #[test]
    fn payload_json_schema_and_bounds() {
        let cfg = test_config();
        let long_name = "A".repeat(400);
        let long_msg = "B".repeat(3000);
        let json_str = build_event_payload_json(
            &cfg,
            "devhash123456",
            Some("tester"),
            "ERROR",
            "playback_error",
            Some(&TelemetryPlaybackContext {
                item_id: Some("item-1".into()),
                item_name: Some(long_name),
                play_method: Some("DirectPlay".into()),
                video_codec: Some("hevc".into()),
                audio_codec: Some("aac".into()),
                is_dolby_vision: false,
            }),
            Some(&TelemetryErrorContext {
                code: "MPV_ERR".into(),
                message: format!("{long_msg} X-Emby-Token=mysecret"),
                domain: "libmpv".into(),
                http_status: Some(502),
                is_fatal: true,
            }),
            &["log1".into(), "log2".into()],
            Some("stack line"),
            Some("evt-1"),
            Some("2026-12-30T23:00:00Z"),
            Some("TestBox"),
        );

        let v: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(v["schema_version"], "1.0");
        assert_eq!(v["event_id"], "evt-1");
        assert_eq!(v["severity"], "ERROR");
        assert_eq!(v["event_type"], "playback_error");
        assert_eq!(v["app"]["name"], "JellyXTV");
        assert_eq!(v["app"]["platform"], "linux-desktop");
        assert_eq!(v["device"]["is_tv"], false);
        assert_eq!(v["user"]["username"], "tester");
        assert_eq!(v["playback"]["item_name"].as_str().unwrap().len(), 256);
        assert_eq!(v["error"]["message"].as_str().unwrap().len(), 2048);
        assert_eq!(v["error"]["http_status"], 502);
        assert!(!v["error"]["message"].as_str().unwrap().contains("mysecret"));
        assert_eq!(v["client_logs"].as_array().unwrap().len(), 2);
        assert_eq!(v["stacktrace"], "stack line");
    }

    #[tokio::test]
    #[ignore]
    async fn live_oci_telemetry_ping() {
        let base_url = std::env::var("JELLYXTV_DEBUG_TELEMETRY_URL")
            .expect("Set JELLYXTV_DEBUG_TELEMETRY_URL");
        let key_id = std::env::var("JELLYXTV_DEBUG_KEY_ID")
            .expect("Set JELLYXTV_DEBUG_KEY_ID");
        let secret = std::env::var("JELLYXTV_DEBUG_SECRET")
            .expect("Set JELLYXTV_DEBUG_SECRET");

        let cfg = DebugTelemetryConfig {
            enabled: true,
            base_url,
            key_id,
            secret,
            platform: format!("{}-desktop", std::env::consts::OS),
            is_tv: false,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        };
        let payload = build_event_payload_json(
            &cfg,
            "live-rust-test-device",
            Some("live_test"),
            "INFO",
            "debug_session_start",
            None,
            None,
            &["live_oci_telemetry_ping".into()],
            None,
            None,
            None,
            None,
        );
        let client = Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap();
        let cb = TelemetryCircuitBreaker::new(CIRCUIT_BREAKER_COOLDOWN_MS, || 0, |_| {});
        let result = post_event_raw(&client, &cfg, &payload, &cb).await;
        assert!(
            matches!(
                result,
                ManualReportResult::Sent | ManualReportResult::IgnoredByAllowlist
            ),
            "Expected Sent or IgnoredByAllowlist, got: {result:?}"
        );
    }
}
