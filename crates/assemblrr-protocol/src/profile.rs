use serde::{Deserialize, Serialize};

use crate::{EpisodeRef, MediaType};

/// A user-bookmarked title synced per Jellyfin profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedTitle {
    pub media_type: MediaType,
    #[serde(default)]
    pub tmdb_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tvdb_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jellyfin_id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
}

impl SavedTitle {
    /// Canonical deduplication key matching Desktop Naelu's `catalogKey()`.
    pub fn key(&self) -> String {
        let mt = match self.media_type {
            MediaType::Movie => "movie",
            MediaType::Tv => "tv",
        };
        if self.tmdb_id > 0 && self.subtitle.is_none() {
            return format!("{mt}:{}", self.tmdb_id);
        }
        if let Some(jf) = self.jellyfin_id.as_deref().filter(|s| !s.is_empty()) {
            return format!("jf:{jf}");
        }
        if let Some(tvdb) = self.tvdb_id {
            return format!("{mt}:tvdb:{tvdb}");
        }
        let year = self
            .year
            .map(|y| y.to_string())
            .unwrap_or_else(|| "null".to_string());
        let subtitle = self.subtitle.as_deref().unwrap_or("null");
        format!("{mt}:{}:{year}:{subtitle}", self.title)
    }

    /// Strips any local/signed non-TMDB poster URLs so persisted profiles never
    /// store session-bound or loopback-only URLs.
    pub fn sanitized(mut self) -> Self {
        self.poster_url = self
            .poster_url
            .and_then(|url| {
                if url.starts_with("https://image.tmdb.org/t/p/") {
                    Some(url.split('?').next().unwrap_or(&url).to_string())
                } else {
                    None
                }
            });
        self
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedTitlesResponse {
    pub items: Vec<SavedTitle>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RequestHistoryStatus {
    Requested,
    Completed,
    Cancelled,
    Removed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestHistoryEntry {
    pub title: String,
    pub media_type: MediaType,
    pub tmdb_id: u64,
    #[serde(default)]
    pub seasons: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<EpisodeRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RequestHistoryStatus>,
    pub date: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequestHistoryResponse {
    pub entries: Vec<RequestHistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordHistoryRequest {
    pub title: String,
    pub media_type: MediaType,
    pub tmdb_id: u64,
    #[serde(default)]
    pub seasons: Vec<u32>,
    #[serde(default)]
    pub episodes: Vec<EpisodeRef>,
    #[serde(default)]
    pub status: Option<RequestHistoryStatus>,
    #[serde(default)]
    pub date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateHistoryStatusRequest {
    pub media_type: MediaType,
    pub tmdb_id: u64,
    pub status: RequestHistoryStatus,
}
