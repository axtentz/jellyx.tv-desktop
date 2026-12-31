use jellyx_core::UserPreferences;
use jellyx_jellyfin::ServerRecord;
use serde_json::Value;
use tauri::State;

use crate::state::AppState;

#[tauri::command]
pub fn prefs_load(state: State<'_, AppState>) -> UserPreferences {
    state.prefs.load()
}

#[tauri::command]
pub fn prefs_save(state: State<'_, AppState>, patch: Value) -> Result<(), String> {
    state.prefs.save(patch).map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn storage_get(state: State<'_, AppState>, key: String) -> Result<Option<Value>, String> {
    state.store.get::<Value>(&key).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn storage_set(
    state: State<'_, AppState>,
    key: String,
    value: Value,
    ttl_ms: Option<u64>,
) -> Result<(), String> {
    state
        .store
        .set(&key, &value, ttl_ms)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn storage_remove(state: State<'_, AppState>, key: String) -> Result<(), String> {
    state.store.remove(&key).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn storage_clear(state: State<'_, AppState>) -> Result<(), String> {
    state.store.clear().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn setup_get_servers(state: State<'_, AppState>) -> Vec<ServerRecord> {
    state.setup.get_servers()
}

#[tauri::command]
pub fn setup_get_current_server_id(state: State<'_, AppState>) -> Option<String> {
    state.setup.get_current_server_id()
}

#[tauri::command]
pub fn setup_get_current_server(state: State<'_, AppState>) -> Option<ServerRecord> {
    state.setup.get_current_server()
}

#[tauri::command]
pub fn setup_set_current_server(
    state: State<'_, AppState>,
    server_id: String,
) -> Option<ServerRecord> {
    state.setup.set_current_server(&server_id)
}

#[tauri::command]
pub fn setup_remove_server(state: State<'_, AppState>, server_id: String) {
    state.setup.remove_server(&server_id);
}

#[tauri::command]
pub fn setup_clear_user_credentials(state: State<'_, AppState>, server_id: Option<String>) {
    state.setup.clear_user_credentials(server_id.as_deref());
}

#[tauri::command]
pub async fn setup_seed_default_server(state: State<'_, AppState>) -> Result<bool, Value> {
    Ok(state.setup.seed_default_server().await)
}

#[tauri::command]
pub async fn setup_add_server(
    state: State<'_, AppState>,
    candidate_urls: Vec<String>,
) -> Result<ServerRecord, Value> {
    state
        .setup
        .add_server(&candidate_urls)
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn setup_connect_with_failover(
    state: State<'_, AppState>,
    server_id: Option<String>,
) -> Result<ServerRecord, Value> {
    state
        .setup
        .connect_with_failover(server_id.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn setup_login(
    state: State<'_, AppState>,
    username: String,
    password: String,
) -> Result<ServerRecord, Value> {
    let record = state
        .setup
        .login(&username, &password)
        .await
        .map_err(|e| e.to_ipc_payload())?;
    state.telemetry.notify_user_authenticated();
    Ok(record)
}

#[tauri::command]
pub async fn setup_login_quick_connect(
    state: State<'_, AppState>,
    secret: String,
) -> Result<ServerRecord, Value> {
    let record = state
        .setup
        .login_with_quick_connect(&secret)
        .await
        .map_err(|e| e.to_ipc_payload())?;
    state.telemetry.notify_user_authenticated();
    Ok(record)
}
