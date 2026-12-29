use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaTrack {
    pub index: i32,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub display_title: String,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_external: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChapterInfo {
    pub name: String,
    pub start_ticks: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrickplayInfo {
    pub width: u32,
    pub height: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub thumbnail_count: u32,
    pub interval_ms: u32,
    pub tile_url_template: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaSegment {
    pub segment_type: String,
    pub start_ticks: u64,
    pub end_ticks: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NextEpisodePointer {
    pub jellyfin_id: String,
    pub title: String,
    pub season_number: Option<u32>,
    pub episode_number: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaybackInfoResponse {
    pub jellyfin_id: String,
    pub media_source_id: String,
    pub play_session_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub stream_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hls_stream_url: Option<String>,
    pub jellyfin_auth_header: String,
    pub position_ticks: u64,
    pub runtime_ticks: u64,
    pub next_episode: Option<NextEpisodePointer>,
    pub audio_tracks: Vec<MediaTrack>,
    pub subtitle_tracks: Vec<MediaTrack>,
    pub chapters: Vec<ChapterInfo>,
    pub trickplay: Option<TrickplayInfo>,
    pub segments: Vec<MediaSegment>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackEventState {
    Start,
    Progress,
    Pause,
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaybackProgressRequest {
    pub state: PlaybackEventState,
    pub position_ticks: u64,
    pub is_paused: bool,
    pub media_source_id: Option<String>,
    pub play_session_id: Option<String>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_method: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaybackProgressResponse {
    pub relayed: bool,
}
