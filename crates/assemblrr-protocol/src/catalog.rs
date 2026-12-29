use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MediaType {
    Movie,
    Tv,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AvailabilityState {
    NotInLibrary,
    Requested,
    Downloading,
    Importing,
    PartiallyAvailable,
    Available,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DownloadProgress {
    pub request_id: String,
    pub percent: f64,
    pub speed_bytes_per_sec: Option<u64>,
    pub eta_seconds: Option<u64>,
    pub status: String,
    pub title: String,
    pub arr_queue_id: u64,
    pub arr_service: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogItem {
    pub media_type: MediaType,
    pub tmdb_id: u64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_url: Option<String>,
    pub availability: AvailabilityState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jellyfin_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_position_ticks: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_ticks: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download: Option<DownloadProgress>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogRow {
    pub id: String,
    pub title: String,
    pub items: Vec<CatalogItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogHomeResponse {
    pub hero: Option<CatalogItem>,
    pub rows: Vec<CatalogRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogSearchResponse {
    pub query: String,
    pub results: Vec<CatalogItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CastMember {
    pub name: String,
    pub character: Option<String>,
    pub profile_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestDiagnostics {
    /// "ok" | "searching" | "blocked" | "unreleased" | "no_releases"
    pub state: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub indexer_count: usize,
    pub download_client_count: usize,
    pub searching: bool,
    pub can_retry_search: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MovieDetailResponse {
    pub tmdb_id: u64,
    pub title: String,
    pub tagline: Option<String>,
    pub overview: String,
    pub year: Option<u16>,
    pub runtime_minutes: Option<u32>,
    pub rating: Option<f64>,
    pub genres: Vec<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub cast: Vec<CastMember>,
    pub availability: AvailabilityState,
    pub jellyfin_id: Option<String>,
    pub resume_position_ticks: Option<u64>,
    pub runtime_ticks: Option<u64>,
    pub download: Option<DownloadProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<RequestDiagnostics>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EpisodeInfo {
    pub season_number: u32,
    pub episode_number: u32,
    pub title: String,
    pub overview: Option<String>,
    pub still_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_date: Option<String>,
    pub availability: AvailabilityState,
    pub jellyfin_id: Option<String>,
    pub resume_position_ticks: Option<u64>,
    pub runtime_ticks: Option<u64>,
    pub download: Option<DownloadProgress>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SeasonInfo {
    pub season_number: u32,
    pub name: String,
    pub episode_count: u32,
    pub available_count: u32,
    pub monitored: bool,
    pub availability: AvailabilityState,
    pub poster_url: Option<String>,
    pub episodes: Vec<EpisodeInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TvDetailResponse {
    pub tmdb_id: u64,
    pub tvdb_id: Option<u64>,
    pub title: String,
    pub tagline: Option<String>,
    pub overview: String,
    pub year: Option<u16>,
    pub rating: Option<f64>,
    pub genres: Vec<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub cast: Vec<CastMember>,
    pub availability: AvailabilityState,
    pub jellyfin_series_id: Option<String>,
    pub play_jellyfin_id: Option<String>,
    pub download: Option<DownloadProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<RequestDiagnostics>,
    pub seasons: Vec<SeasonInfo>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EpisodeRef {
    pub season_number: u32,
    pub episode_number: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateRequestPayload {
    pub media_type: MediaType,
    pub tmdb_id: u64,
    #[serde(default)]
    pub seasons: Option<Vec<u32>>,
    #[serde(default)]
    pub episodes: Option<Vec<EpisodeRef>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetrySearchPayload {
    pub media_type: MediaType,
    pub tmdb_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetrySearchResponse {
    pub triggered: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateRequestResponse {
    pub request_id: String,
    pub media_type: MediaType,
    pub tmdb_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub status: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DownloadItem {
    pub request_id: String,
    pub arr_service: String,
    pub arr_queue_id: u64,
    pub media_type: MediaType,
    pub tmdb_id: Option<u64>,
    pub tvdb_id: Option<u64>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    pub release_title: String,
    pub status: String,
    pub percent: f64,
    pub size_bytes: u64,
    pub size_left_bytes: u64,
    pub speed_bytes_per_sec: Option<u64>,
    pub eta_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DownloadsResponse {
    pub downloads: Vec<DownloadItem>,
}

/// Global qBittorrent transfer speed limits (`0` = unlimited).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransferLimits {
    #[serde(default)]
    pub download_bytes_per_sec: u64,
    #[serde(default)]
    pub upload_bytes_per_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CancelRequestResponse {
    pub request_id: String,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeleteLibraryResponse {
    pub media_type: MediaType,
    pub tmdb_id: u64,
    pub deleted: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingEpisode {
    pub request_id: String,
    pub episode_id: u64,
    pub season_number: u32,
    pub episode_number: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_date: Option<String>,
    /// "searching" | "blocked" | "unreleased" | "no_releases"
    pub state: String,
    pub summary: String,
    pub searching: bool,
    pub can_retry_search: bool,
}

/// Monitored titles with missing files and no current transfer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingRequest {
    pub request_id: String,
    pub media_type: MediaType,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    pub tmdb_id: Option<u64>,
    pub tvdb_id: Option<u64>,
    pub seasons: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub searching_seasons: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<EpisodeRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episode_statuses: Vec<PendingEpisode>,
    pub diagnostics: RequestDiagnostics,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingRequestsResponse {
    pub requests: Vec<PendingRequest>,
    pub warnings: Vec<String>,
}
