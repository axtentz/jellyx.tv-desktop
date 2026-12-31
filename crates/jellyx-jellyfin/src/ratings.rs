use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use parking_lot::RwLock;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::client::encode_path_segment;
use crate::dto::{RatingSummary, RottenTomatoesStatus};
use crate::setup::StringKvStore;

pub const RT_FRESH_THRESHOLD: u32 = 60;
pub const RATINGS_CACHE_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const DEFAULT_RATINGS_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_RATINGS_CONCURRENCY: usize = 3;
const CACHE_KEY_PREFIX: &str = "jellyx:ratings:";

#[derive(Debug, Clone)]
pub struct RatingsConfig {
    pub ratings_proxy_url: Option<String>,
    pub omdb_api_key: Option<String>,
    pub tmdb_api_key: Option<String>,
    pub mdblist_api_key: Option<String>,
    pub timeout_ms: u64,
    pub max_concurrency: usize,
}

impl Default for RatingsConfig {
    fn default() -> Self {
        Self {
            ratings_proxy_url: None,
            omdb_api_key: None,
            tmdb_api_key: None,
            mdblist_api_key: None,
            timeout_ms: DEFAULT_RATINGS_TIMEOUT_MS,
            max_concurrency: DEFAULT_RATINGS_CONCURRENCY,
        }
    }
}

impl RatingsConfig {
    pub fn from_env() -> Self {
        let non_empty = |keys: &[&str]| -> Option<String> {
            for key in keys {
                if let Ok(val) = std::env::var(key) {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
            None
        };

        Self {
            ratings_proxy_url: non_empty(&["JELLYX_RATINGS_PROXY_URL", "RATINGS_PROXY_URL"]),
            omdb_api_key: non_empty(&["JELLYX_OMDB_API_KEY", "OMDB_API_KEY"]),
            tmdb_api_key: non_empty(&["JELLYX_TMDB_API_KEY", "TMDB_API_KEY"]),
            mdblist_api_key: non_empty(&["JELLYX_MDBLIST_API_KEY", "MDBLIST_API_KEY"]),
            timeout_ms: DEFAULT_RATINGS_TIMEOUT_MS,
            max_concurrency: DEFAULT_RATINGS_CONCURRENCY,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct EnrichedRatingsRequest {
    pub item_id: String,
    pub community_rating: Option<f64>,
    pub critic_rating: Option<f64>,
    pub provider_ids: Option<HashMap<String, String>>,
    pub is_series: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedRatingsRecord {
    imdb_rating: Option<f64>,
    tmdb_percentage: Option<u32>,
    rt_critic_percentage: Option<u32>,
    rt_audience_percentage: Option<u32>,
    updated_at_epoch_ms: i64,
}

pub struct RatingsRepository {
    http: Client,
    config: RatingsConfig,
    memory_cache: RwLock<HashMap<String, CachedRatingsRecord>>,
    disk_store: Option<Arc<dyn StringKvStore>>,
    semaphore: Arc<Semaphore>,
}

impl RatingsRepository {
    pub fn new(config: RatingsConfig, disk_store: Option<Arc<dyn StringKvStore>>) -> Self {
        let timeout_ms = if config.timeout_ms > 0 {
            config.timeout_ms
        } else {
            DEFAULT_RATINGS_TIMEOUT_MS
        };
        let concurrency = config.max_concurrency.max(1);

        let http = Client::builder()
            .timeout(Duration::from_millis(timeout_ms))
            .pool_max_idle_per_host(6)
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            http,
            config,
            memory_cache: RwLock::new(HashMap::new()),
            disk_store,
            semaphore: Arc::new(Semaphore::new(concurrency)),
        }
    }

    pub fn max_concurrency(&self) -> usize {
        self.config.max_concurrency.max(1)
    }

    /// Immediate (0 ms) extraction of native Jellyfin ratings.
    pub fn extract_native_ratings(
        &self,
        community_rating: Option<f64>,
        critic_rating: Option<f64>,
    ) -> RatingSummary {
        let imdb_rating = community_rating.filter(|v| v.is_finite());
        let rt_critic_percentage = critic_rating
            .filter(|v| v.is_finite())
            .map(clamp_percentage);

        RatingSummary {
            imdb_rating,
            tmdb_percentage: None,
            rt_critic_percentage,
            rt_critic_status: compute_rt_status(rt_critic_percentage),
            rt_audience_percentage: None,
        }
    }

    /// Returns enriched ratings using in-memory + optional disk cache (7-day TTL)
    /// and a concurrency-limited (default 3) HTTP semaphore for external providers.
    pub async fn get_enriched_ratings(&self, req: EnrichedRatingsRequest) -> RatingSummary {
        let native = self.extract_native_ratings(req.community_rating, req.critic_rating);
        let cache_key = format!("{CACHE_KEY_PREFIX}{}", req.item_id);
        let now_ms = Utc::now().timestamp_millis();

        if let Some(cached) = self.read_cached(&cache_key) {
            if now_ms - cached.updated_at_epoch_ms <= RATINGS_CACHE_TTL_MS {
                return merge_ratings(&native, &cached);
            }
        }

        let imdb_id = find_provider_id(req.provider_ids.as_ref(), "Imdb");
        let tmdb_id = find_provider_id(req.provider_ids.as_ref(), "Tmdb");

        let has_proxy = self
            .config
            .ratings_proxy_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_direct_keys = self
            .config
            .omdb_api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .config
                .tmdb_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .config
                .mdblist_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());

        if (!has_proxy && !has_direct_keys) || (imdb_id.is_none() && tmdb_id.is_none()) {
            return RatingSummary {
                tmdb_percentage: native
                    .tmdb_percentage
                    .or_else(|| derive_tmdb_from_community(req.community_rating, tmdb_id.as_deref())),
                ..native
            };
        }

        let Ok(_permit) = self.semaphore.acquire().await else {
            return native;
        };

        let mut imdb_rating = native.imdb_rating;
        let mut rt_critic_percentage = native.rt_critic_percentage;
        let mut rt_audience_percentage = native.rt_audience_percentage;
        let mut tmdb_percentage = native.tmdb_percentage;

        let mut proxy_succeeded = false;
        if let Some(proxy_url) = self.config.ratings_proxy_url.as_deref() {
            if let Some(proxied) = self
                .fetch_proxy_ratings(proxy_url, imdb_id.as_deref(), tmdb_id.as_deref(), req.is_series)
                .await
            {
                let has_any = proxied.imdb_rating.is_some()
                    || proxied.rt_critic_percentage.is_some()
                    || proxied.rt_audience_percentage.is_some()
                    || proxied.tmdb_percentage.is_some();
                if has_any {
                    proxy_succeeded = true;
                    if proxied.imdb_rating.is_some() {
                        imdb_rating = proxied.imdb_rating;
                    }
                    if proxied.rt_critic_percentage.is_some() {
                        rt_critic_percentage = proxied.rt_critic_percentage;
                    }
                    if proxied.rt_audience_percentage.is_some() {
                        rt_audience_percentage = proxied.rt_audience_percentage;
                    }
                    if proxied.tmdb_percentage.is_some() {
                        tmdb_percentage = proxied.tmdb_percentage;
                    }
                }
            }
        }

        if !proxy_succeeded && has_direct_keys {
            if let (Some(api_key), Some(imdb)) = (self.config.omdb_api_key.as_deref(), imdb_id.as_deref()) {
                if let Some(omdb) = self.fetch_omdb_ratings(imdb, api_key).await {
                    if omdb.imdb_rating.is_some() {
                        imdb_rating = omdb.imdb_rating;
                    }
                    if omdb.rt_critic_percentage.is_some() {
                        rt_critic_percentage = omdb.rt_critic_percentage;
                    }
                    if omdb.rt_audience_percentage.is_some() {
                        rt_audience_percentage = omdb.rt_audience_percentage;
                    }
                }
            }

            if let (Some(api_key), Some(imdb)) = (self.config.mdblist_api_key.as_deref(), imdb_id.as_deref()) {
                if let Some(mdblist) = self.fetch_mdblist_ratings(imdb, api_key).await {
                    if imdb_rating.is_none() {
                        imdb_rating = mdblist.imdb_rating;
                    }
                    if rt_critic_percentage.is_none() {
                        rt_critic_percentage = mdblist.rt_critic_percentage;
                    }
                    if rt_audience_percentage.is_none() {
                        rt_audience_percentage = mdblist.rt_audience_percentage;
                    }
                    if tmdb_percentage.is_none() {
                        tmdb_percentage = mdblist.tmdb_percentage;
                    }
                }
            }

            if tmdb_percentage.is_none() {
                if let (Some(api_key), Some(tmdb)) = (self.config.tmdb_api_key.as_deref(), tmdb_id.as_deref()) {
                    tmdb_percentage = self.fetch_tmdb_percentage(tmdb, req.is_series, api_key).await;
                }
            }
        }

        if tmdb_percentage.is_none() {
            tmdb_percentage = derive_tmdb_from_community(req.community_rating, tmdb_id.as_deref());
        }

        let record = CachedRatingsRecord {
            imdb_rating,
            tmdb_percentage,
            rt_critic_percentage,
            rt_audience_percentage,
            updated_at_epoch_ms: now_ms,
        };
        self.write_cached(&cache_key, &record);

        RatingSummary {
            imdb_rating,
            tmdb_percentage,
            rt_critic_percentage,
            rt_critic_status: compute_rt_status(rt_critic_percentage),
            rt_audience_percentage,
        }
    }

    fn read_cached(&self, cache_key: &str) -> Option<CachedRatingsRecord> {
        if let Some(rec) = self.memory_cache.read().get(cache_key).cloned() {
            return Some(rec);
        }
        let store = self.disk_store.as_ref()?;
        let raw = store.get(cache_key)?;
        let rec: CachedRatingsRecord = serde_json::from_str(&raw).ok()?;
        self.memory_cache
            .write()
            .insert(cache_key.to_string(), rec.clone());
        Some(rec)
    }

    fn write_cached(&self, cache_key: &str, record: &CachedRatingsRecord) {
        self.memory_cache
            .write()
            .insert(cache_key.to_string(), record.clone());
        if let Some(store) = &self.disk_store {
            if let Ok(raw) = serde_json::to_string(record) {
                store.set(cache_key, &raw);
            }
        }
    }

    async fn fetch_json(&self, url: &str) -> Option<Value> {
        let resp = self
            .http
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<Value>().await.ok()
    }

    async fn fetch_proxy_ratings(
        &self,
        proxy_url: &str,
        imdb_id: Option<&str>,
        tmdb_id: Option<&str>,
        is_series: bool,
    ) -> Option<RatingSummary> {
        let media_type = if is_series { "tv" } else { "movie" };
        let mut params = vec![format!("type={media_type}")];
        if let Some(id) = imdb_id {
            params.push(format!("imdbId={}", encode_path_segment(id)));
        }
        if let Some(id) = tmdb_id {
            params.push(format!("tmdbId={}", encode_path_segment(id)));
        }
        let sep = if proxy_url.contains('?') { '&' } else { '?' };
        let url = format!("{}{sep}{}", proxy_url.trim(), params.join("&"));

        let json = self.fetch_json(&url).await?;
        let rt_critic = json
            .get("rtCriticPercentage")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .map(clamp_percentage);

        Some(RatingSummary {
            imdb_rating: json
                .get("imdbRating")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite()),
            tmdb_percentage: json
                .get("tmdbPercentage")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .map(clamp_percentage),
            rt_critic_percentage: rt_critic,
            rt_critic_status: compute_rt_status(rt_critic),
            rt_audience_percentage: json
                .get("rtAudiencePercentage")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .map(clamp_percentage),
        })
    }

    async fn fetch_omdb_ratings(&self, imdb_id: &str, api_key: &str) -> Option<RatingSummary> {
        let url = format!(
            "https://www.omdbapi.com/?i={}&apikey={}",
            encode_path_segment(imdb_id),
            encode_path_segment(api_key)
        );
        let json = self.fetch_json(&url).await?;
        if json.get("Response").and_then(Value::as_str) == Some("False") {
            return None;
        }

        let imdb_rating = json
            .get("imdbRating")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite());

        let mut rt_critic_percentage = None;
        if let Some(arr) = json.get("Ratings").and_then(Value::as_array) {
            for entry in arr {
                if entry.get("Source").and_then(Value::as_str) == Some("Rotten Tomatoes") {
                    if let Some(val_str) = entry.get("Value").and_then(Value::as_str) {
                        if let Ok(parsed) = val_str.trim().trim_end_matches('%').parse::<f64>() {
                            if parsed.is_finite() {
                                rt_critic_percentage = Some(clamp_percentage(parsed));
                            }
                        }
                    }
                }
            }
        }

        Some(RatingSummary {
            imdb_rating,
            tmdb_percentage: None,
            rt_critic_percentage,
            rt_critic_status: compute_rt_status(rt_critic_percentage),
            rt_audience_percentage: None,
        })
    }

    async fn fetch_mdblist_ratings(&self, imdb_id: &str, api_key: &str) -> Option<RatingSummary> {
        let url = format!(
            "https://mdblist.com/api/?i={}&apikey={}",
            encode_path_segment(imdb_id),
            encode_path_segment(api_key)
        );
        let json = self.fetch_json(&url).await?;
        let arr = json.get("ratings").and_then(Value::as_array)?;

        let mut imdb_rating = None;
        let mut rt_critic_percentage = None;
        let mut rt_audience_percentage = None;
        let mut tmdb_percentage = None;

        for entry in arr {
            let Some(val) = entry.get("value").and_then(Value::as_f64).filter(|v| v.is_finite()) else {
                continue;
            };
            match entry.get("source").and_then(Value::as_str) {
                Some("imdb") => imdb_rating = Some(val),
                Some("tomatoes") => rt_critic_percentage = Some(clamp_percentage(val)),
                Some("tomatoesaudience") => rt_audience_percentage = Some(clamp_percentage(val)),
                Some("tmdb") => tmdb_percentage = Some(clamp_percentage(val)),
                _ => {}
            }
        }

        Some(RatingSummary {
            imdb_rating,
            tmdb_percentage,
            rt_critic_percentage,
            rt_critic_status: compute_rt_status(rt_critic_percentage),
            rt_audience_percentage,
        })
    }

    async fn fetch_tmdb_percentage(
        &self,
        tmdb_id: &str,
        is_series: bool,
        api_key: &str,
    ) -> Option<u32> {
        let (primary, fallback) = if is_series {
            ("tv", "movie")
        } else {
            ("movie", "tv")
        };
        if let Some(pct) = self
            .fetch_tmdb_endpoint_percentage(primary, tmdb_id, api_key)
            .await
        {
            return Some(pct);
        }
        self.fetch_tmdb_endpoint_percentage(fallback, tmdb_id, api_key)
            .await
    }

    async fn fetch_tmdb_endpoint_percentage(
        &self,
        media_type: &str,
        tmdb_id: &str,
        api_key: &str,
    ) -> Option<u32> {
        let url = format!(
            "https://api.themoviedb.org/3/{media_type}/{}?api_key={}",
            encode_path_segment(tmdb_id),
            encode_path_segment(api_key)
        );
        let json = self.fetch_json(&url).await?;
        let avg = json
            .get("vote_average")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)?;
        Some(clamp_percentage(avg * 10.0))
    }
}

fn clamp_percentage(value: f64) -> u32 {
    value.round().clamp(0.0, 100.0) as u32
}

fn compute_rt_status(percentage: Option<u32>) -> Option<RottenTomatoesStatus> {
    percentage.map(|p| {
        if p >= RT_FRESH_THRESHOLD {
            RottenTomatoesStatus::Fresh
        } else {
            RottenTomatoesStatus::Rotten
        }
    })
}

fn find_provider_id(
    provider_ids: Option<&HashMap<String, String>>,
    target_key: &str,
) -> Option<String> {
    let map = provider_ids?;
    let target = target_key.to_ascii_lowercase();
    for (k, v) in map {
        if k.to_ascii_lowercase() == target {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn derive_tmdb_from_community(community_rating: Option<f64>, tmdb_id: Option<&str>) -> Option<u32> {
    if tmdb_id.is_none() {
        return None;
    }
    let rating = community_rating.filter(|v| v.is_finite() && *v > 0.0)?;
    Some(clamp_percentage(rating * 10.0))
}

fn merge_ratings(native: &RatingSummary, cached: &CachedRatingsRecord) -> RatingSummary {
    let rt_critic_percentage = cached.rt_critic_percentage.or(native.rt_critic_percentage);
    RatingSummary {
        imdb_rating: cached.imdb_rating.or(native.imdb_rating),
        tmdb_percentage: cached.tmdb_percentage.or(native.tmdb_percentage),
        rt_critic_percentage,
        rt_critic_status: compute_rt_status(rt_critic_percentage),
        rt_audience_percentage: cached.rt_audience_percentage,
    }
}
