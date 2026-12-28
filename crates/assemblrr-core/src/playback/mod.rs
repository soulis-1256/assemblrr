use std::sync::Arc;

use assemblrr_protocol::{
    ChapterInfo, MediaTrack, NextEpisodePointer, PlaybackInfoResponse, PlaybackProgressRequest,
    PlaybackProgressResponse, TrickplayInfo,
};
use rand::Rng;

use crate::error::CoreResult;
use crate::services::{build_mediabrowser_header, JellyfinClient, JellyfinPlaybackReport};

pub struct PlaybackEngine {
    jellyfin: Arc<dyn JellyfinClient>,
}

impl PlaybackEngine {
    pub fn new(jellyfin: Arc<dyn JellyfinClient>) -> Self {
        Self { jellyfin }
    }

    pub async fn get_playback_info(
        &self,
        jellyfin_id: &str,
        user_id: Option<&str>,
        jf_token: &str,
    ) -> CoreResult<PlaybackInfoResponse> {
        let (detail, segments) = tokio::join!(
            self.jellyfin.get_item_detail(jellyfin_id, user_id, jf_token),
            self.jellyfin.get_media_segments(jellyfin_id, jf_token),
        );
        let detail = detail?;
        let segments = segments.unwrap_or_default();

        let base = self.jellyfin.base_url();
        let stream_url = format!("{base}/Videos/{}/stream?static=true", detail.id);
        let jellyfin_auth_header = build_mediabrowser_header(Some(jf_token));

        let mut audio_tracks = Vec::new();
        let mut subtitle_tracks = Vec::new();

        for s in &detail.streams {
            if s.stream_type.eq_ignore_ascii_case("Audio") {
                audio_tracks.push(MediaTrack {
                    index: s.index,
                    codec: s.codec.clone(),
                    language: s.language.clone(),
                    display_title: s.display_title.clone(),
                    is_default: s.is_default,
                    is_forced: s.is_forced,
                    is_external: s.is_external,
                    external_url: None,
                    channels: s.channels,
                });
            } else if s.stream_type.eq_ignore_ascii_case("Subtitle") {
                let ext_url = if s.is_external {
                    let ext = s.codec.as_deref().unwrap_or("srt");
                    Some(format!(
                        "{base}/Videos/{}/{}/Subtitles/{}/Stream.{ext}",
                        detail.id, detail.media_source_id, s.index
                    ))
                } else {
                    None
                };
                subtitle_tracks.push(MediaTrack {
                    index: s.index,
                    codec: s.codec.clone(),
                    language: s.language.clone(),
                    display_title: s.display_title.clone(),
                    is_default: s.is_default,
                    is_forced: s.is_forced,
                    is_external: s.is_external,
                    external_url: ext_url,
                    channels: None,
                });
            }
        }

        let chapters = detail
            .chapters
            .into_iter()
            .map(|c| ChapterInfo {
                name: c.name,
                start_ticks: c.start_ticks,
            })
            .collect();

        let trickplay = detail.trickplay.map(|t| TrickplayInfo {
            width: t.width,
            height: t.height,
            tile_width: t.tile_width,
            tile_height: t.tile_height,
            thumbnail_count: t.thumbnail_count,
            interval_ms: t.interval_ms,
            tile_url_template: format!(
                "{base}/Videos/{}/Trickplay/{}/{{index}}.jpg",
                detail.id, t.width
            ),
        });

        let next_episode = if let Some(series_id) = &detail.series_id {
            self.find_next_episode(
                series_id,
                detail.season_number,
                detail.episode_number,
                user_id,
                jf_token,
            )
            .await
        } else {
            None
        };

        let (title, subtitle) = match (&detail.series_name, detail.season_number, detail.episode_number) {
            (Some(series), Some(s), Some(e)) => (
                series.clone(),
                Some(format!("S{s:02}E{e:02} · {}", detail.name)),
            ),
            _ => (detail.name.clone(), None),
        };

        let mut session_bytes = [0u8; 16];
        rand::rng().fill(&mut session_bytes);
        let play_session_id = hex::encode(session_bytes);

        Ok(PlaybackInfoResponse {
            jellyfin_id: detail.id,
            media_source_id: detail.media_source_id,
            play_session_id,
            title,
            subtitle,
            stream_url,
            jellyfin_auth_header,
            position_ticks: detail.position_ticks,
            runtime_ticks: detail.runtime_ticks,
            next_episode,
            audio_tracks,
            subtitle_tracks,
            chapters,
            trickplay,
            segments,
        })
    }

    async fn find_next_episode(
        &self,
        series_id: &str,
        season: Option<u32>,
        episode: Option<u32>,
        user_id: Option<&str>,
        jf_token: &str,
    ) -> Option<NextEpisodePointer> {
        let (cur_s, cur_e) = (season?, episode?);
        let mut episodes = self
            .jellyfin
            .list_series_episodes(series_id, user_id, jf_token)
            .await
            .ok()?;
        episodes.sort_by_key(|e| (e.season_number.unwrap_or(0), e.episode_number.unwrap_or(0)));
        episodes
            .into_iter()
            .find(|e| {
                let s = e.season_number.unwrap_or(0);
                let ep = e.episode_number.unwrap_or(0);
                (s == cur_s && ep > cur_e) || s > cur_s
            })
            .map(|next| NextEpisodePointer {
                jellyfin_id: next.id,
                title: next.name,
                season_number: next.season_number,
                episode_number: next.episode_number,
            })
    }

    pub async fn report_progress(
        &self,
        jellyfin_id: &str,
        jf_token: &str,
        req: &PlaybackProgressRequest,
    ) -> CoreResult<PlaybackProgressResponse> {
        let report = JellyfinPlaybackReport {
            item_id: jellyfin_id.to_string(),
            state: req.state,
            position_ticks: req.position_ticks,
            is_paused: req.is_paused,
            media_source_id: req.media_source_id.clone(),
            play_session_id: req.play_session_id.clone(),
            audio_stream_index: req.audio_stream_index,
            subtitle_stream_index: req.subtitle_stream_index,
        };
        self.jellyfin.report_playback(jf_token, &report).await?;
        Ok(PlaybackProgressResponse { relayed: true })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::traits::*;
    use assemblrr_protocol::{MediaSegment, PlaybackEventState};
    use async_trait::async_trait;
    use tokio::sync::Mutex;

    struct MockPlaybackJf {
        reports: Mutex<Vec<JellyfinPlaybackReport>>,
    }

    #[async_trait]
    impl JellyfinClient for MockPlaybackJf {
        fn base_url(&self) -> &str {
            "http://127.0.0.1:8096"
        }
        async fn authenticate_by_name(&self, _: &str, _: &str) -> CoreResult<JellyfinAuthSession> {
            unreachable!()
        }
        async fn resume_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![])
        }
        async fn next_up_items(&self, _: &str, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![])
        }
        async fn list_movies(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![])
        }
        async fn list_series(&self, _: &str) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![])
        }
        async fn list_series_episodes(
            &self,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> CoreResult<Vec<JellyfinLibraryItem>> {
            Ok(vec![
                JellyfinLibraryItem {
                    genres: vec![],
                    id: "ep1".into(),
                    item_type: "Episode".into(),
                    name: "Pilot".into(),
                    series_name: Some("Show".into()),
                    series_id: Some("ser1".into()),
                    season_number: Some(1),
                    episode_number: Some(1),
                    overview: None,
                    year: None,
                    tmdb_id: None,
                    tvdb_id: None,
                    position_ticks: 0,
                    runtime_ticks: 0,
                    has_backdrop: true,
                },
                JellyfinLibraryItem {
                    genres: vec![],
                    id: "ep2".into(),
                    item_type: "Episode".into(),
                    name: "Second".into(),
                    series_name: Some("Show".into()),
                    series_id: Some("ser1".into()),
                    season_number: Some(1),
                    episode_number: Some(2),
                    overview: None,
                    year: None,
                    tmdb_id: None,
                    tvdb_id: None,
                    position_ticks: 0,
                    runtime_ticks: 0,
                    has_backdrop: true,
                },
            ])
        }
        async fn get_item_detail(
            &self,
            id: &str,
            _: Option<&str>,
            _: &str,
        ) -> CoreResult<JellyfinItemDetail> {
            Ok(JellyfinItemDetail {
                id: id.to_string(),
                media_source_id: "src1".into(),
                name: "Pilot".into(),
                series_name: Some("Show".into()),
                series_id: Some("ser1".into()),
                season_number: Some(1),
                episode_number: Some(1),
                position_ticks: 600_000_000,
                runtime_ticks: 30_000_000_000,
                streams: vec![
                    JellyfinMediaStream {
                        index: 1,
                        stream_type: "Audio".into(),
                        codec: Some("eac3".into()),
                        language: Some("eng".into()),
                        display_title: "English 5.1".into(),
                        is_default: true,
                        is_forced: false,
                        is_external: false,
                        channels: Some(6),
                    },
                    JellyfinMediaStream {
                        index: 2,
                        stream_type: "Subtitle".into(),
                        codec: Some("srt".into()),
                        language: Some("eng".into()),
                        display_title: "English (External)".into(),
                        is_default: false,
                        is_forced: false,
                        is_external: true,
                        channels: None,
                    },
                ],
                chapters: vec![JellyfinChapter {
                    name: "Opening".into(),
                    start_ticks: 0,
                }],
                trickplay: Some(JellyfinTrickplayMeta {
                    width: 320,
                    height: 180,
                    tile_width: 10,
                    tile_height: 10,
                    thumbnail_count: 250,
                    interval_ms: 10_000,
                }),
            })
        }
        async fn get_media_segments(&self, _: &str, _: &str) -> CoreResult<Vec<MediaSegment>> {
            Ok(vec![MediaSegment {
                segment_type: "Intro".into(),
                start_ticks: 100_000_000,
                end_ticks: 900_000_000,
            }])
        }
        async fn report_playback(&self, _: &str, r: &JellyfinPlaybackReport) -> CoreResult<()> {
            self.reports.lock().await.push(r.clone());
            Ok(())
        }
        async fn trigger_library_refresh_safe(&self, _: &str) -> CoreResult<bool> {
            Ok(true)
        }
    }

    #[tokio::test]
    async fn builds_direct_play_descriptor_with_next_episode_trickplay_and_segments() {
        let jf = Arc::new(MockPlaybackJf {
            reports: Mutex::new(vec![]),
        });
        let engine = PlaybackEngine::new(jf.clone());
        let info = engine
            .get_playback_info("ep1", Some("u1"), "secret-tok")
            .await
            .unwrap();

        assert_eq!(info.stream_url, "http://127.0.0.1:8096/Videos/ep1/stream?static=true");
        assert!(info.jellyfin_auth_header.starts_with("MediaBrowser "));
        assert!(info.jellyfin_auth_header.contains("Token=\"secret-tok\""));
        assert_eq!(info.audio_tracks.len(), 1);
        assert_eq!(info.subtitle_tracks.len(), 1);
        assert_eq!(
            info.subtitle_tracks[0].external_url.as_deref(),
            Some("http://127.0.0.1:8096/Videos/ep1/src1/Subtitles/2/Stream.srt")
        );
        assert_eq!(info.segments.len(), 1);
        assert_eq!(info.segments[0].segment_type, "Intro");
        assert_eq!(info.next_episode.as_ref().unwrap().jellyfin_id, "ep2");
        assert!(info.trickplay.is_some());

        let relayed = engine
            .report_progress(
                "ep1",
                "secret-tok",
                &PlaybackProgressRequest {
                    state: PlaybackEventState::Progress,
                    position_ticks: 900_000_000,
                    is_paused: false,
                    media_source_id: Some("src1".into()),
                    play_session_id: Some(info.play_session_id.clone()),
                    audio_stream_index: Some(1),
                    subtitle_stream_index: Some(2),
                },
            )
            .await
            .unwrap();
        assert!(relayed.relayed);
        assert_eq!(jf.reports.lock().await.len(), 1);
    }
}
