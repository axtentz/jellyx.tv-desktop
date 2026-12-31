use std::collections::HashMap;

use jellyx_jellyfin::{
    AuthResult, BaseItemDto, EnrichedRatingsRequest, GetLiveTvProgramsOptions,
    GetPlaybackInfoOptions, ItemsFilterOptions, JellyfinSystemInfo, JellyfinUserDto,
    LiveTvChannelDto, LiveTvProgramDto, MediaSegment, PlaybackInfoResponse,
    PlaybackProgressInfoDto, PlaybackStartInfoDto, PlaybackStopInfoDto, QueryFiltersDto,
    QuickConnectResult, RatingSummary, SyncPlayCommand, SyncPlayGroupInfo,
};
use serde::Deserialize;
use serde_json::Value;
use tauri::State;

use crate::state::AppState;

// --- Deserialization helpers matching TypeScript IPC payloads ---

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResumeItemsInput {
    pub user_id: Option<String>,
    pub limit: Option<u32>,
    pub include_item_types: Option<Vec<String>>,
    pub fields: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NextUpInput {
    pub user_id: Option<String>,
    pub series_id: Option<String>,
    pub limit: Option<u32>,
    pub enable_resumable: Option<bool>,
    pub fields: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LatestMediaInput {
    pub parent_id: Option<String>,
    pub user_id: Option<String>,
    pub limit: Option<u32>,
    pub fields: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ParentFilterInput {
    pub user_id: Option<String>,
    pub parent_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StudiosInput {
    pub user_id: Option<String>,
    pub parent_id: Option<String>,
    pub start_index: Option<u32>,
    pub limit: Option<u32>,
    pub max_pages: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SuggestionsInput {
    pub user_id: Option<String>,
    pub limit: Option<u32>,
    #[serde(rename = "type")]
    pub item_types: Option<Vec<String>>,
    pub fields: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FavoriteItemsInput {
    pub user_id: Option<String>,
    pub limit: Option<u32>,
    pub include_item_types: Option<Vec<String>>,
    pub fields: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ItemsFilterInput {
    pub user_id: Option<String>,
    pub parent_id: Option<String>,
    pub include_item_types: Option<Vec<String>>,
    pub exclude_item_types: Option<Vec<String>>,
    pub recursive: Option<bool>,
    pub genres: Option<Vec<String>>,
    pub studios: Option<Vec<String>>,
    pub studio_ids: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub filters: Option<Vec<String>>,
    pub sort_by: Option<Vec<String>>,
    pub sort_order: Option<Vec<String>>,
    pub start_index: Option<u32>,
    pub limit: Option<u32>,
    pub ids: Option<Vec<String>>,
    pub fields: Option<Vec<String>>,
    pub person_ids: Option<Vec<String>>,
    pub search_term: Option<String>,
    pub max_premiere_date: Option<String>,
    pub min_premiere_date: Option<String>,
}

impl From<ItemsFilterInput> for ItemsFilterOptions {
    fn from(input: ItemsFilterInput) -> Self {
        Self {
            user_id: input.user_id,
            parent_id: input.parent_id,
            include_item_types: input.include_item_types,
            exclude_item_types: input.exclude_item_types,
            recursive: input.recursive,
            genres: input.genres,
            studios: input.studios,
            studio_ids: input.studio_ids,
            tags: input.tags,
            filters: input.filters,
            sort_by: input.sort_by,
            sort_order: input.sort_order,
            start_index: input.start_index,
            limit: input.limit,
            ids: input.ids,
            fields: input.fields,
            person_ids: input.person_ids,
            search_term: input.search_term,
            max_premiere_date: input.max_premiere_date,
            min_premiere_date: input.min_premiere_date,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EpisodesInput {
    pub series_id: String,
    pub season_id: Option<String>,
    pub user_id: Option<String>,
    pub fields: Option<Vec<String>>,
    pub start_item_id: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SimilarItemsInput {
    pub item_id: String,
    pub limit: Option<u32>,
    pub user_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiveTvChannelsInput {
    pub user_id: Option<String>,
    pub fields: Option<Vec<String>>,
    pub sort: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiveTvProgramsInput {
    pub user_id: Option<String>,
    pub channel_ids: Option<Vec<String>>,
    pub window_hours: Option<i64>,
    pub min_end_date: Option<String>,
    pub max_start_date: Option<String>,
    pub limit: Option<u32>,
    pub fields: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaybackInfoInput {
    pub item_id: String,
    pub user_id: Option<String>,
    pub max_streaming_bitrate: Option<u64>,
    pub start_time_ticks: Option<i64>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
    pub media_source_id: Option<String>,
    pub live_stream_id: Option<String>,
    pub enable_direct_play: Option<bool>,
    pub enable_direct_stream: Option<bool>,
    pub enable_transcoding: Option<bool>,
    pub allow_video_stream_copy: Option<bool>,
    pub allow_audio_stream_copy: Option<bool>,
    pub auto_open_live_stream: Option<bool>,
    pub device_profile: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EnrichedRatingsInput {
    pub item_id: String,
    pub community_rating: Option<f64>,
    pub critic_rating: Option<f64>,
    pub provider_ids: Option<HashMap<String, Option<String>>>,
    pub is_series: bool,
}

// --- System & Authentication ---

#[tauri::command]
pub fn jf_set_base_url(state: State<'_, AppState>, base_url: String) {
    state.jellyfin.set_base_url(&base_url);
}

#[tauri::command]
pub fn jf_set_auth(
    state: State<'_, AppState>,
    access_token: Option<String>,
    user_id: Option<String>,
) {
    state.jellyfin.set_auth(access_token, user_id);
}

#[tauri::command]
pub async fn jf_get_public_system_info(
    state: State<'_, AppState>,
    base_url_override: Option<String>,
) -> Result<JellyfinSystemInfo, Value> {
    state
        .jellyfin
        .get_public_system_info(base_url_override.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_current_user(
    state: State<'_, AppState>,
) -> Result<Option<JellyfinUserDto>, Value> {
    if state.jellyfin.access_token().is_none() {
        return Ok(None);
    }
    state
        .jellyfin
        .get_current_user()
        .await
        .map(Some)
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_authenticate_by_name(
    state: State<'_, AppState>,
    username: String,
    password: String,
) -> Result<AuthResult, Value> {
    state
        .jellyfin
        .authenticate_by_name(&username, &password)
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_is_quick_connect_enabled(state: State<'_, AppState>) -> Result<bool, Value> {
    state
        .jellyfin
        .is_quick_connect_enabled()
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_initiate_quick_connect(
    state: State<'_, AppState>,
) -> Result<QuickConnectResult, Value> {
    state
        .jellyfin
        .initiate_quick_connect()
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_quick_connect_state(
    state: State<'_, AppState>,
    secret: String,
) -> Result<QuickConnectResult, Value> {
    state
        .jellyfin
        .get_quick_connect_state(&secret)
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_authenticate_with_quick_connect(
    state: State<'_, AppState>,
    secret: String,
) -> Result<AuthResult, Value> {
    state
        .jellyfin
        .authenticate_with_quick_connect(&secret)
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_post_capabilities(state: State<'_, AppState>) -> Result<(), Value> {
    state
        .jellyfin
        .post_capabilities(None, None, None)
        .await
        .map_err(|e| e.to_ipc_payload())
}

// --- Library & Discovery ---

#[tauri::command]
pub async fn jf_get_views(
    state: State<'_, AppState>,
    user_id_override: Option<String>,
) -> Result<Vec<BaseItemDto>, Value> {
    state
        .jellyfin
        .get_views(user_id_override.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_resume_items(
    state: State<'_, AppState>,
    options: Option<ResumeItemsInput>,
) -> Result<Vec<BaseItemDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_resume_items(
            opts.user_id.as_deref(),
            opts.limit,
            opts.include_item_types.as_deref(),
            opts.fields.as_deref(),
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_next_up(
    state: State<'_, AppState>,
    options: Option<NextUpInput>,
) -> Result<Vec<BaseItemDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_next_up(
            opts.user_id.as_deref(),
            opts.series_id.as_deref(),
            opts.limit,
            opts.enable_resumable,
            opts.fields.as_deref(),
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_latest_media(
    state: State<'_, AppState>,
    options: Option<LatestMediaInput>,
) -> Result<Vec<BaseItemDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_latest_media(
            opts.parent_id.as_deref(),
            opts.user_id.as_deref(),
            opts.limit,
            opts.fields.as_deref(),
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_genres(
    state: State<'_, AppState>,
    options: Option<ParentFilterInput>,
) -> Result<Vec<BaseItemDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_genres(opts.user_id.as_deref(), opts.parent_id.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_studios(
    state: State<'_, AppState>,
    options: Option<StudiosInput>,
) -> Result<Vec<BaseItemDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_studios(
            opts.user_id.as_deref(),
            opts.parent_id.as_deref(),
            opts.start_index,
            opts.limit,
            opts.max_pages,
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_suggestions(
    state: State<'_, AppState>,
    options: Option<SuggestionsInput>,
) -> Result<Vec<BaseItemDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_suggestions(
            opts.user_id.as_deref(),
            opts.limit,
            opts.item_types.as_deref(),
            opts.fields.as_deref(),
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_favorite_items(
    state: State<'_, AppState>,
    options: Option<FavoriteItemsInput>,
) -> Result<Vec<BaseItemDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_favorite_items(
            opts.user_id.as_deref(),
            opts.limit,
            opts.include_item_types.as_deref(),
            opts.fields.as_deref(),
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_person(
    state: State<'_, AppState>,
    person_id: String,
    user_id_override: Option<String>,
) -> Result<BaseItemDto, Value> {
    state
        .jellyfin
        .get_person(&person_id, user_id_override.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_person_items(
    state: State<'_, AppState>,
    options: ItemsFilterInput,
) -> Result<Vec<BaseItemDto>, Value> {
    let person_ids = options.person_ids.clone().unwrap_or_default();
    state
        .jellyfin
        .get_person_items(&person_ids, options.into())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_search_items(
    state: State<'_, AppState>,
    options: ItemsFilterInput,
) -> Result<Vec<BaseItemDto>, Value> {
    let search_term = options.search_term.clone().unwrap_or_default();
    state
        .jellyfin
        .search_items(&search_term, options.into())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_items_by_filter(
    state: State<'_, AppState>,
    filter: Option<ItemsFilterInput>,
) -> Result<Vec<BaseItemDto>, Value> {
    state
        .jellyfin
        .get_items_by_filter(filter.unwrap_or_default().into())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_query_filters(
    state: State<'_, AppState>,
    parent_id: Option<String>,
) -> Result<QueryFiltersDto, Value> {
    state
        .jellyfin
        .get_query_filters(parent_id.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_item(
    state: State<'_, AppState>,
    item_id: String,
    user_id_override: Option<String>,
) -> Result<BaseItemDto, Value> {
    state
        .jellyfin
        .get_item(&item_id, user_id_override.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_seasons(
    state: State<'_, AppState>,
    series_id: String,
    user_id_override: Option<String>,
) -> Result<Vec<BaseItemDto>, Value> {
    state
        .jellyfin
        .get_seasons(&series_id, user_id_override.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_episodes(
    state: State<'_, AppState>,
    options: EpisodesInput,
) -> Result<Vec<BaseItemDto>, Value> {
    state
        .jellyfin
        .get_episodes(
            &options.series_id,
            options.season_id.as_deref(),
            options.user_id.as_deref(),
            options.fields.as_deref(),
            options.start_item_id.as_deref(),
            options.limit,
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_similar_items(
    state: State<'_, AppState>,
    options: SimilarItemsInput,
) -> Result<Vec<BaseItemDto>, Value> {
    state
        .jellyfin
        .get_similar_items(
            &options.item_id,
            options.limit,
            options.user_id.as_deref(),
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_mark_played(
    state: State<'_, AppState>,
    item_id: String,
    played: bool,
    user_id_override: Option<String>,
) -> Result<(), Value> {
    state
        .jellyfin
        .mark_played(&item_id, played, user_id_override.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_set_favorite(
    state: State<'_, AppState>,
    item_id: String,
    favorite: bool,
    user_id_override: Option<String>,
) -> Result<(), Value> {
    state
        .jellyfin
        .set_favorite(&item_id, favorite, user_id_override.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

// --- Live TV & EPG ---

#[tauri::command]
pub async fn jf_get_live_tv_channel(
    state: State<'_, AppState>,
    channel_id: String,
    user_id_override: Option<String>,
) -> Result<LiveTvChannelDto, Value> {
    state
        .jellyfin
        .get_live_tv_channel(&channel_id, user_id_override.as_deref())
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_live_tv_channels(
    state: State<'_, AppState>,
    options: Option<LiveTvChannelsInput>,
) -> Result<Vec<LiveTvChannelDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_live_tv_channels(
            opts.user_id.as_deref(),
            opts.fields.as_deref(),
            opts.sort.unwrap_or(true),
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_get_live_tv_programs(
    state: State<'_, AppState>,
    options: Option<LiveTvProgramsInput>,
) -> Result<Vec<LiveTvProgramDto>, Value> {
    let opts = options.unwrap_or_default();
    state
        .jellyfin
        .get_live_tv_programs(GetLiveTvProgramsOptions {
            user_id: opts.user_id,
            channel_ids: opts.channel_ids,
            window_hours: opts.window_hours,
            min_end_date: opts.min_end_date,
            max_start_date: opts.max_start_date,
            limit: opts.limit,
            fields: opts.fields,
        })
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_close_live_stream(
    state: State<'_, AppState>,
    live_stream_id: String,
) -> Result<(), Value> {
    state
        .jellyfin
        .close_live_stream(&live_stream_id)
        .await
        .map_err(|e| e.to_ipc_payload())
}

// --- Playback & Media URLs ---

#[tauri::command]
pub async fn jf_get_playback_info(
    state: State<'_, AppState>,
    options: PlaybackInfoInput,
) -> Result<PlaybackInfoResponse, Value> {
    state
        .jellyfin
        .get_playback_info(
            &options.item_id,
            GetPlaybackInfoOptions {
                user_id: options.user_id,
                max_streaming_bitrate: options.max_streaming_bitrate,
                start_time_ticks: options.start_time_ticks,
                audio_stream_index: options.audio_stream_index,
                subtitle_stream_index: options.subtitle_stream_index,
                media_source_id: options.media_source_id,
                live_stream_id: options.live_stream_id,
                enable_direct_play: options.enable_direct_play,
                enable_direct_stream: options.enable_direct_stream,
                enable_transcoding: options.enable_transcoding,
                allow_video_stream_copy: options.allow_video_stream_copy,
                allow_audio_stream_copy: options.allow_audio_stream_copy,
                auto_open_live_stream: options.auto_open_live_stream,
                device_profile: options.device_profile,
            },
        )
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_report_playback_start(
    state: State<'_, AppState>,
    info: PlaybackStartInfoDto,
) -> Result<(), Value> {
    state
        .jellyfin
        .report_playback_start(info)
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_report_playback_progress(
    state: State<'_, AppState>,
    info: PlaybackProgressInfoDto,
) -> Result<(), Value> {
    state
        .jellyfin
        .report_playback_progress(info)
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_report_playback_stopped(
    state: State<'_, AppState>,
    info: PlaybackStopInfoDto,
) -> Result<(), Value> {
    state
        .jellyfin
        .report_playback_stopped(info)
        .await
        .map_err(|e| e.to_ipc_payload())
}

// --- Segments ---

#[tauri::command]
pub async fn jf_get_media_segments(
    state: State<'_, AppState>,
    item_id: String,
) -> Result<Vec<MediaSegment>, Value> {
    Ok(state.jellyfin.get_media_segments(&item_id).await)
}

#[tauri::command]
pub async fn jf_get_intro_skipper_timestamps(
    state: State<'_, AppState>,
    item_id: String,
) -> Result<Vec<MediaSegment>, Value> {
    Ok(state.jellyfin.get_intro_skipper_timestamps(&item_id).await)
}

// --- SyncPlay ---

#[tauri::command]
pub async fn jf_syncplay_list_groups(
    state: State<'_, AppState>,
) -> Result<Vec<SyncPlayGroupInfo>, Value> {
    Ok(state.jellyfin.syncplay_list_groups().await)
}

#[tauri::command]
pub async fn jf_syncplay_create_group(
    state: State<'_, AppState>,
    group_name: String,
) -> Result<(), Value> {
    state
        .jellyfin
        .syncplay_create_group(&group_name)
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_syncplay_join_group(
    state: State<'_, AppState>,
    group_id: String,
) -> Result<(), Value> {
    state
        .jellyfin
        .syncplay_join_group(&group_id)
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_syncplay_leave_group(state: State<'_, AppState>) -> Result<(), Value> {
    state
        .jellyfin
        .syncplay_leave_group()
        .await
        .map_err(|e| e.to_ipc_payload())
}

#[tauri::command]
pub async fn jf_syncplay_send_command(
    state: State<'_, AppState>,
    command: SyncPlayCommand,
) -> Result<(), Value> {
    state
        .jellyfin
        .syncplay_send_command(command)
        .await
        .map_err(|e| e.to_ipc_payload())
}

// --- Ratings ---

#[tauri::command]
pub async fn ratings_get_enriched(
    state: State<'_, AppState>,
    request: EnrichedRatingsInput,
) -> Result<RatingSummary, String> {
    let provider_ids = request.provider_ids.map(|map| {
        map.into_iter()
            .filter_map(|(k, v)| v.map(|val| (k, val)))
            .collect::<HashMap<String, String>>()
    });

    Ok(state
        .ratings
        .get_enriched_ratings(EnrichedRatingsRequest {
            item_id: request.item_id,
            community_rating: request.community_rating,
            critic_rating: request.critic_rating,
            provider_ids,
            is_series: request.is_series,
        })
        .await)
}

// --- Session WebSocket ---

#[tauri::command]
pub async fn session_set_credentials(
    state: State<'_, AppState>,
    base_url: String,
    access_token: Option<String>,
) -> Result<(), String> {
    state.session.set_credentials(base_url, access_token);
    Ok(())
}

#[tauri::command]
pub async fn session_start(state: State<'_, AppState>) -> Result<(), String> {
    state.session.start();
    Ok(())
}

#[tauri::command]
pub async fn session_stop(state: State<'_, AppState>) -> Result<(), String> {
    state.session.stop();
    Ok(())
}

#[tauri::command]
pub async fn session_suspend(state: State<'_, AppState>) -> Result<(), String> {
    state.session.suspend();
    Ok(())
}

#[tauri::command]
pub async fn session_resume(state: State<'_, AppState>) -> Result<(), String> {
    state.session.resume();
    Ok(())
}
