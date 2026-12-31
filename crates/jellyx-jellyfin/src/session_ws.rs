use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

use crate::client::encode_path_segment;
use crate::dto::{SessionAlert, SyncPlayEvent};
use crate::error::{JellyfinError, DEFAULT_CONCURRENT_BLOCK_KEYWORDS};

pub const DEFAULT_KEEP_ALIVE_INTERVAL_MS: u64 = 20_000;
pub const DEFAULT_INITIAL_BACKOFF_MS: u64 = 1_000;
pub const DEFAULT_MAX_BACKOFF_MS: u64 = 30_000;
pub const DEFAULT_ALERT_HEADER: &str = "Jellyx.tv";
pub const DEFAULT_REVOKED_REASON: &str =
    "Tu sesión fue cerrada o tu acceso fue restringido por un administrador.";

const UNAUTHORIZED_TOKENS: &[&str] = &["401", "unauthorized", "invalid token", "403", "forbidden"];

#[derive(Debug, Clone)]
pub enum ParsedSocketMessage {
    ForceKeepAlive,
    KeepAlive,
    Alert(SessionAlert),
    SyncPlay(SyncPlayEvent),
    UserDataChanged(Value),
    SessionEnded(String),
    Ignored,
}

#[derive(Debug, Clone)]
pub struct SessionEventManagerConfig {
    pub base_url: Option<String>,
    pub access_token: Option<String>,
    pub device_id: String,
    pub keep_alive_interval_ms: u64,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl SessionEventManagerConfig {
    pub fn new(device_id: impl Into<String>) -> Self {
        Self {
            base_url: None,
            access_token: None,
            device_id: device_id.into(),
            keep_alive_interval_ms: DEFAULT_KEEP_ALIVE_INTERVAL_MS,
            initial_backoff_ms: DEFAULT_INITIAL_BACKOFF_MS,
            max_backoff_ms: DEFAULT_MAX_BACKOFF_MS,
        }
    }
}

struct Credentials {
    base_url: String,
    access_token: Option<String>,
}

pub struct SessionEventManager {
    credentials: Arc<Mutex<Credentials>>,
    device_id: String,
    keep_alive_interval_ms: u64,
    initial_backoff_ms: u64,
    max_backoff_ms: u64,

    alert_tx: broadcast::Sender<SessionAlert>,
    syncplay_tx: broadcast::Sender<SyncPlayEvent>,
    user_data_tx: broadcast::Sender<Value>,

    listening: Arc<AtomicBool>,
    suspended: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
    task_handle: Mutex<Option<JoinHandle<()>>>,
    on_open: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
}

impl SessionEventManager {
    pub fn new(config: SessionEventManagerConfig) -> Self {
        let (alert_tx, _) = broadcast::channel(64);
        let (syncplay_tx, _) = broadcast::channel(64);
        let (user_data_tx, _) = broadcast::channel(64);

        Self {
            credentials: Arc::new(Mutex::new(Credentials {
                base_url: config.base_url.unwrap_or_default(),
                access_token: config.access_token.filter(|s| !s.is_empty()),
            })),
            device_id: config.device_id,
            keep_alive_interval_ms: config.keep_alive_interval_ms,
            initial_backoff_ms: config.initial_backoff_ms.max(50),
            max_backoff_ms: config.max_backoff_ms.max(config.initial_backoff_ms.max(50)),
            alert_tx,
            syncplay_tx,
            user_data_tx,
            listening: Arc::new(AtomicBool::new(false)),
            suspended: Arc::new(AtomicBool::new(false)),
            shutdown_notify: Arc::new(Notify::new()),
            task_handle: Mutex::new(None),
            on_open: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_credentials(&self, base_url: impl Into<String>, access_token: Option<String>) {
        let mut creds = self.credentials.lock();
        creds.base_url = base_url.into();
        creds.access_token = access_token.filter(|s| !s.is_empty());
    }

    pub fn set_on_open_handler(&self, handler: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.on_open.lock() = handler;
    }

    pub fn subscribe_alerts(&self) -> broadcast::Receiver<SessionAlert> {
        self.alert_tx.subscribe()
    }

    pub fn subscribe_syncplay(&self) -> broadcast::Receiver<SyncPlayEvent> {
        self.syncplay_tx.subscribe()
    }

    pub fn subscribe_user_data_changed(&self) -> broadcast::Receiver<Value> {
        self.user_data_tx.subscribe()
    }

    pub fn is_listening(&self) -> bool {
        self.listening.load(Ordering::SeqCst)
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended.load(Ordering::SeqCst)
    }

    pub fn build_socket_url(&self) -> Result<String, JellyfinError> {
        let creds = self.credentials.lock();
        let token = creds.access_token.as_deref().unwrap_or("");
        build_socket_url(&creds.base_url, token, &self.device_id)
    }

    pub fn emit_session_revoked(&self, reason: Option<&str>) {
        let _ = self.alert_tx.send(SessionAlert::SessionRevoked {
            reason: reason.unwrap_or(DEFAULT_REVOKED_REASON).to_string(),
        });
    }

    pub fn start(&self) {
        if self.listening.swap(true, Ordering::SeqCst) {
            return;
        }
        self.suspended.store(false, Ordering::SeqCst);
        self.spawn_loop();
    }

    pub fn stop(&self) {
        self.listening.store(false, Ordering::SeqCst);
        self.suspended.store(false, Ordering::SeqCst);
        self.shutdown_notify.notify_waiters();
        if let Some(handle) = self.task_handle.lock().take() {
            handle.abort();
        }
    }

    pub fn suspend(&self) {
        if !self.is_listening() || self.suspended.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shutdown_notify.notify_waiters();
        if let Some(handle) = self.task_handle.lock().take() {
            handle.abort();
        }
    }

    pub fn resume(&self) {
        if !self.is_listening() || !self.suspended.swap(false, Ordering::SeqCst) {
            return;
        }
        self.spawn_loop();
    }

    fn spawn_loop(&self) {
        let creds = Arc::clone(&self.credentials);
        let device_id = self.device_id.clone();
        let keep_alive_ms = self.keep_alive_interval_ms;
        let initial_backoff_ms = self.initial_backoff_ms;
        let max_backoff_ms = self.max_backoff_ms;
        let alert_tx = self.alert_tx.clone();
        let syncplay_tx = self.syncplay_tx.clone();
        let user_data_tx = self.user_data_tx.clone();
        let listening = Arc::clone(&self.listening);
        let suspended = Arc::clone(&self.suspended);
        let shutdown = Arc::clone(&self.shutdown_notify);
        let on_open = Arc::clone(&self.on_open);

        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            warn!("SessionEventManager::spawn_loop called outside a Tokio runtime; skipping WebSocket start");
            listening.store(false, Ordering::SeqCst);
            return;
        };

        let handle = runtime.spawn(async move {
            let mut backoff_ms = initial_backoff_ms;

            while listening.load(Ordering::SeqCst) && !suspended.load(Ordering::SeqCst) {
                let url = {
                    let c = creds.lock();
                    match c.access_token.as_deref() {
                        Some(tok) if !c.base_url.trim().is_empty() => {
                            build_socket_url(&c.base_url, tok, &device_id)
                        }
                        _ => {
                            listening.store(false, Ordering::SeqCst);
                            return;
                        }
                    }
                };

                let Ok(ws_url) = url else {
                    listening.store(false, Ordering::SeqCst);
                    return;
                };

                debug!(url = %ws_url, "Connecting Jellyfin WebSocket");
                let connect_result = connect_async(&ws_url).await;

                let ws_stream = match connect_result {
                    Ok((stream, _resp)) => {
                        info!("Jellyfin WebSocket connected");
                        backoff_ms = initial_backoff_ms;
                        if let Some(cb) = on_open.lock().clone() {
                            cb();
                        }
                        stream
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        warn!(error = %msg, "Jellyfin WebSocket connect failed");
                        if contains_unauthorized_token(&msg) {
                            listening.store(false, Ordering::SeqCst);
                            let _ = alert_tx.send(SessionAlert::SessionRevoked {
                                reason: DEFAULT_REVOKED_REASON.to_string(),
                            });
                            return;
                        }
                        if !sleep_or_shutdown(&shutdown, Duration::from_millis(backoff_ms)).await {
                            return;
                        }
                        backoff_ms = (backoff_ms.saturating_mul(2)).min(max_backoff_ms);
                        continue;
                    }
                };

                let (mut sink, mut stream) = ws_stream.split();
                let mut keep_alive_interval = if keep_alive_ms > 0 {
                    Some(tokio::time::interval(Duration::from_millis(keep_alive_ms)))
                } else {
                    None
                };
                if let Some(iv) = &mut keep_alive_interval {
                    iv.tick().await; // consume immediate first tick
                }

                let mut should_stop = false;

                loop {
                    tokio::select! {
                        _ = shutdown.notified() => {
                            let _ = sink.send(Message::Close(None)).await;
                            should_stop = true;
                            break;
                        }
                        _ = async {
                            if let Some(iv) = &mut keep_alive_interval {
                                iv.tick().await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {
                            let payload = json!({ "MessageType": "KeepAlive" }).to_string();
                            if sink.send(Message::Text(payload)).await.is_err() {
                                break;
                            }
                        }
                        next_msg = stream.next() => {
                            let Some(frame) = next_msg else {
                                break;
                            };
                            match frame {
                                Ok(Message::Text(text)) => {
                                    backoff_ms = initial_backoff_ms;
                                    match parse_socket_message(&text) {
                                        ParsedSocketMessage::ForceKeepAlive => {
                                            let payload = json!({ "MessageType": "KeepAlive" }).to_string();
                                            let _ = sink.send(Message::Text(payload)).await;
                                        }
                                        ParsedSocketMessage::KeepAlive | ParsedSocketMessage::Ignored => {}
                                        ParsedSocketMessage::Alert(alert) => {
                                            let _ = alert_tx.send(alert);
                                        }
                                        ParsedSocketMessage::SyncPlay(ev) => {
                                            let _ = syncplay_tx.send(ev);
                                        }
                                        ParsedSocketMessage::UserDataChanged(data) => {
                                            let _ = user_data_tx.send(data);
                                        }
                                        ParsedSocketMessage::SessionEnded(reason) => {
                                            let _ = alert_tx.send(SessionAlert::SessionRevoked { reason });
                                            listening.store(false, Ordering::SeqCst);
                                            should_stop = true;
                                            break;
                                        }
                                    }
                                }
                                Ok(Message::Close(frame_opt)) => {
                                    if let Some(cf) = frame_opt {
                                        let code = u16::from(cf.code);
                                        let reason = cf.reason.to_string();
                                        if matches!(code, 4001 | 4003 | 1008)
                                            || contains_unauthorized_token(&reason)
                                        {
                                            listening.store(false, Ordering::SeqCst);
                                            let _ = alert_tx.send(SessionAlert::SessionRevoked {
                                                reason: if reason.is_empty() {
                                                    DEFAULT_REVOKED_REASON.to_string()
                                                } else {
                                                    reason
                                                },
                                            });
                                            should_stop = true;
                                        }
                                    }
                                    break;
                                }
                                Ok(Message::Ping(bytes)) => {
                                    let _ = sink.send(Message::Pong(bytes)).await;
                                }
                                Ok(_) => {}
                                Err(err) => {
                                    warn!(error = %err, "Jellyfin WebSocket read error");
                                    break;
                                }
                            }
                        }
                    }
                }

                if should_stop || !listening.load(Ordering::SeqCst) || suspended.load(Ordering::SeqCst) {
                    break;
                }

                if !sleep_or_shutdown(&shutdown, Duration::from_millis(backoff_ms)).await {
                    break;
                }
                backoff_ms = (backoff_ms.saturating_mul(2)).min(max_backoff_ms);
            }
        });

        *self.task_handle.lock() = Some(handle);
    }
}

impl Drop for SessionEventManager {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn sleep_or_shutdown(notify: &Notify, duration: Duration) -> bool {
    tokio::select! {
        _ = notify.notified() => false,
        _ = tokio::time::sleep(duration) => true,
    }
}

pub fn build_socket_url(
    base_url: &str,
    access_token: &str,
    device_id: &str,
) -> Result<String, JellyfinError> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() || access_token.trim().is_empty() {
        return Err(JellyfinError::Other(
            "Cannot build Jellyfin WebSocket URL without baseUrl and accessToken.".to_string(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    let ws_base = if lower.starts_with("https://") {
        format!("wss://{}", &trimmed[8..])
    } else if lower.starts_with("http://") {
        format!("ws://{}", &trimmed[7..])
    } else if lower.starts_with("ws://") || lower.starts_with("wss://") {
        trimmed.to_string()
    } else {
        format!("wss://{trimmed}")
    };

    Ok(format!(
        "{ws_base}/socket?api_key={}&deviceId={}",
        encode_path_segment(access_token),
        encode_path_segment(device_id)
    ))
}

pub fn parse_socket_message(raw: &str) -> ParsedSocketMessage {
    let Ok(msg) = serde_json::from_str::<Value>(raw) else {
        return ParsedSocketMessage::Ignored;
    };

    let msg_type = msg
        .get("MessageType")
        .or_else(|| msg.get("messageType"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let data = msg.get("Data").or_else(|| msg.get("data"));

    match msg_type.as_str() {
        "forcekeepalive" => ParsedSocketMessage::ForceKeepAlive,
        "keepalive" => ParsedSocketMessage::KeepAlive,
        "generalcommand" => {
            let Some(data) = data.filter(|v| v.is_object()) else {
                return ParsedSocketMessage::Ignored;
            };
            let name = get_str(data, &["Name", "name"]).trim().to_ascii_lowercase();
            if name != "displaymessage" && name != "display_message" {
                return ParsedSocketMessage::Ignored;
            }
            let args = data
                .get("Arguments")
                .or_else(|| data.get("arguments"))
                .filter(|v| v.is_object());
            let (header, text, timeout_ms) = if let Some(args) = args {
                let raw_header = get_str(args, &["Header", "header"]).trim();
                let header = if raw_header.is_empty() {
                    DEFAULT_ALERT_HEADER.to_string()
                } else {
                    raw_header.to_string()
                };
                let text = get_str(args, &["Text", "text"]).to_string();
                let timeout_ms = parse_timeout_ms(args.get("TimeoutMs").or_else(|| args.get("timeoutMs")));
                (header, text, timeout_ms)
            } else {
                (DEFAULT_ALERT_HEADER.to_string(), String::new(), None)
            };

            let is_concurrent_stream_block = is_concurrent_block_text(&header, &text);
            ParsedSocketMessage::Alert(SessionAlert::DisplayMessage {
                header,
                text,
                timeout_ms,
                is_concurrent_stream_block,
            })
        }
        "playstate" => {
            let Some(data) = data.filter(|v| v.is_object()) else {
                return ParsedSocketMessage::Ignored;
            };
            let cmd = get_str(data, &["Command", "command"])
                .trim()
                .to_ascii_lowercase();
            if cmd == "stop" {
                ParsedSocketMessage::Alert(SessionAlert::ForceStopPlayback)
            } else {
                ParsedSocketMessage::Ignored
            }
        }
        "userdatachanged" => {
            ParsedSocketMessage::UserDataChanged(data.cloned().unwrap_or(Value::Null))
        }
        "syncplaycommand" => {
            let Some(data) = data.filter(|v| v.is_object()) else {
                return ParsedSocketMessage::Ignored;
            };
            let command = get_str(data, &["Command", "command"]);
            if command.is_empty() {
                return ParsedSocketMessage::Ignored;
            }
            let position_ticks = data
                .get("PositionTicks")
                .or_else(|| data.get("positionTicks"))
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)));
            let when = get_opt_str(data, &["When", "when"]);
            ParsedSocketMessage::SyncPlay(SyncPlayEvent::Command {
                command: command.to_string(),
                position_ticks,
                when,
            })
        }
        "syncplaygroupupdate" => {
            let Some(data) = data.filter(|v| v.is_object()) else {
                return ParsedSocketMessage::Ignored;
            };
            let group_id = get_str(data, &["GroupId", "groupId"]);
            if group_id.is_empty() {
                return ParsedSocketMessage::Ignored;
            }
            let update_type = get_opt_str(data, &["Type", "type"]);
            ParsedSocketMessage::SyncPlay(SyncPlayEvent::GroupUpdated {
                group_id: group_id.to_string(),
                update_type,
            })
        }
        "sessionended" => {
            let reason = data
                .and_then(|d| get_opt_str(d, &["Reason", "reason", "Message", "message"]))
                .unwrap_or_else(|| DEFAULT_REVOKED_REASON.to_string());
            ParsedSocketMessage::SessionEnded(reason)
        }
        _ => ParsedSocketMessage::Ignored,
    }
}

pub fn is_concurrent_block_text(header: &str, text: &str) -> bool {
    let haystack = format!("{header}\n{text}").to_lowercase();
    DEFAULT_CONCURRENT_BLOCK_KEYWORDS
        .iter()
        .any(|kw| haystack.contains(kw))
}

pub fn contains_unauthorized_token(text: &str) -> bool {
    let lower = text.to_lowercase();
    UNAUTHORIZED_TOKENS.iter().any(|tok| lower.contains(tok))
}

fn get_str<'a>(obj: &'a Value, keys: &[&str]) -> &'a str {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str) {
            return s;
        }
    }
    ""
}

fn get_opt_str(obj: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    None
}

fn parse_timeout_ms(val: Option<&Value>) -> Option<i64> {
    let v = val?;
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(f) = v.as_f64().filter(|f| f.is_finite()) {
        return Some(f.round() as i64);
    }
    v.as_str()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|f| f.is_finite())
        .map(|f| f.round() as i64)
}
