use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use assemblrr_protocol::{
    EpisodeRef, MediaType, RecordHistoryRequest, RequestHistoryEntry, RequestHistoryStatus,
    SavedTitle,
};
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tokio::sync::Mutex;

use crate::config::{set_dir_mode_0700, write_private_file};
use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ProfileDocument {
    #[serde(default)]
    saved: Vec<SavedTitle>,
    #[serde(default)]
    history: Vec<RequestHistoryEntry>,
}

/// Persistent per-Jellyfin-user profile store for synced Saved Titles and
/// Request History (`<state_dir>/profiles/<sanitized_user_id>.json`).
pub struct ProfileStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl ProfileStore {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join("profiles"),
            lock: Mutex::new(()),
        }
    }

    fn profile_path(&self, user_id: &str) -> CoreResult<PathBuf> {
        let trimmed = user_id.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Validation("user_id cannot be empty".to_string()));
        }
        let safe: String = trimmed
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if safe.is_empty() || safe.chars().all(|c| c == '_') {
            return Err(CoreError::Validation(format!(
                "invalid user_id '{user_id}'"
            )));
        }
        Ok(self.dir.join(format!("{safe}.json")))
    }

    fn read_doc(&self, path: &Path) -> CoreResult<ProfileDocument> {
        if !path.exists() {
            return Ok(ProfileDocument::default());
        }
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| {
            CoreError::ConfigFormat(format!("invalid profile file {}: {e}", path.display()))
        })
    }

    fn write_doc(&self, path: &Path, doc: &ProfileDocument) -> CoreResult<()> {
        fs::create_dir_all(&self.dir)?;
        set_dir_mode_0700(&self.dir);
        let rendered = serde_json::to_string_pretty(doc)
            .map_err(|e| CoreError::ConfigFormat(format!("serialize profile failed: {e}")))?;
        write_private_file(path, &rendered)
    }

    /// Returns saved titles newest-first.
    pub async fn list_saved(&self, user_id: &str) -> CoreResult<Vec<SavedTitle>> {
        let _guard = self.lock.lock().await;
        let path = self.profile_path(user_id)?;
        let doc = self.read_doc(&path)?;
        Ok(doc.saved.into_iter().rev().collect())
    }

    /// Upserts a saved title (moving it to newest) and returns the full newest-first list.
    pub async fn upsert_saved(
        &self,
        user_id: &str,
        item: SavedTitle,
    ) -> CoreResult<Vec<SavedTitle>> {
        let _guard = self.lock.lock().await;
        let path = self.profile_path(user_id)?;
        let mut doc = self.read_doc(&path)?;
        let clean = item.sanitized();
        let key = clean.key();
        doc.saved.retain(|existing| existing.key() != key);
        doc.saved.push(clean);
        self.write_doc(&path, &doc)?;
        Ok(doc.saved.into_iter().rev().collect())
    }

    /// Removes a saved title by canonical `SavedTitle::key()` and returns `(removed, newest_first)`.
    pub async fn remove_saved(
        &self,
        user_id: &str,
        key: &str,
    ) -> CoreResult<(bool, Vec<SavedTitle>)> {
        let _guard = self.lock.lock().await;
        let path = self.profile_path(user_id)?;
        let mut doc = self.read_doc(&path)?;
        let before = doc.saved.len();
        doc.saved.retain(|existing| existing.key() != key);
        let removed = doc.saved.len() != before;
        if removed {
            self.write_doc(&path, &doc)?;
        }
        Ok((removed, doc.saved.into_iter().rev().collect()))
    }

    /// Returns deduplicated request history newest-first.
    pub async fn list_history(&self, user_id: &str) -> CoreResult<Vec<RequestHistoryEntry>> {
        let _guard = self.lock.lock().await;
        let path = self.profile_path(user_id)?;
        let doc = self.read_doc(&path)?;
        Ok(deduplicate_history(doc.history).into_iter().rev().collect())
    }

    /// Records/merges a history entry and returns the updated newest-first list.
    pub async fn record_history(
        &self,
        user_id: &str,
        req: RecordHistoryRequest,
    ) -> CoreResult<Vec<RequestHistoryEntry>> {
        let _guard = self.lock.lock().await;
        let path = self.profile_path(user_id)?;
        let mut doc = self.read_doc(&path)?;
        let entry = RequestHistoryEntry {
            title: req.title,
            media_type: req.media_type,
            tmdb_id: req.tmdb_id,
            seasons: req.seasons,
            episodes: req.episodes,
            status: req.status,
            date: req
                .date
                .filter(|d| !d.trim().is_empty())
                .unwrap_or_else(now_rfc3339),
        };
        upsert_history_entry(&mut doc.history, entry);
        self.write_doc(&path, &doc)?;
        Ok(doc.history.into_iter().rev().collect())
    }

    /// Updates an existing history entry's status (moving it to newest).
    /// Returns `(updated, newest_first)`.
    pub async fn mark_history_status(
        &self,
        user_id: &str,
        media_type: MediaType,
        tmdb_id: u64,
        status: RequestHistoryStatus,
    ) -> CoreResult<(bool, Vec<RequestHistoryEntry>)> {
        let _guard = self.lock.lock().await;
        let path = self.profile_path(user_id)?;
        let mut doc = self.read_doc(&path)?;
        doc.history = deduplicate_history(doc.history);
        let Some(pos) = doc
            .history
            .iter()
            .position(|e| e.media_type == media_type && e.tmdb_id == tmdb_id)
        else {
            return Ok((false, doc.history.into_iter().rev().collect()));
        };
        let mut entry = doc.history.remove(pos);
        entry.status = Some(status);
        entry.date = now_rfc3339();
        doc.history.push(entry);
        self.write_doc(&path, &doc)?;
        Ok((true, doc.history.into_iter().rev().collect()))
    }

    /// Marks/records a `Completed` history update across profiles that tracked
    /// `(media_type, tmdb_id)` (or every existing profile if none tracked it yet).
    /// Returns the `user_id`s whose history files changed.
    pub async fn record_completion_across_profiles(
        &self,
        title: &str,
        media_type: MediaType,
        tmdb_id: u64,
    ) -> CoreResult<Vec<String>> {
        if tmdb_id == 0 || title.trim().is_empty() {
            return Ok(vec![]);
        }
        let _guard = self.lock.lock().await;
        if !self.dir.exists() {
            return Ok(vec![]);
        }

        let mut files: Vec<(String, PathBuf, ProfileDocument)> = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(doc) = self.read_doc(&path) {
                files.push((stem.to_string(), path, doc));
            }
        }
        if files.is_empty() {
            return Ok(vec![]);
        }

        let matched_any = files.iter().any(|(_, _, doc)| {
            doc.history
                .iter()
                .any(|e| e.media_type == media_type && e.tmdb_id == tmdb_id)
        });

        let mut updated_users = Vec::new();
        let now = now_rfc3339();
        for (uid, path, mut doc) in files {
            let has_item = doc
                .history
                .iter()
                .any(|e| e.media_type == media_type && e.tmdb_id == tmdb_id);
            if matched_any && !has_item {
                continue;
            }
            upsert_history_entry(
                &mut doc.history,
                RequestHistoryEntry {
                    title: title.to_string(),
                    media_type,
                    tmdb_id,
                    seasons: vec![],
                    episodes: vec![],
                    status: Some(RequestHistoryStatus::Completed),
                    date: now.clone(),
                },
            );
            self.write_doc(&path, &doc)?;
            updated_users.push(uid);
        }

        Ok(updated_users)
    }

    pub async fn clear_history(&self, user_id: &str) -> CoreResult<()> {
        let _guard = self.lock.lock().await;
        let path = self.profile_path(user_id)?;
        let mut doc = self.read_doc(&path)?;
        if !doc.history.is_empty() {
            doc.history.clear();
            self.write_doc(&path, &doc)?;
        }
        Ok(())
    }
}

fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

fn merge_entries(prev: RequestHistoryEntry, next: RequestHistoryEntry) -> RequestHistoryEntry {
    let mut seasons_set: BTreeSet<u32> = prev.seasons.into_iter().collect();
    seasons_set.extend(next.seasons);
    let seasons: Vec<u32> = seasons_set.iter().copied().collect();

    let mut episodes: Vec<EpisodeRef> = prev
        .episodes
        .into_iter()
        .filter(|e| !seasons_set.contains(&e.season_number))
        .collect();
    for ep in next.episodes {
        if !seasons_set.contains(&ep.season_number) && !episodes.contains(&ep) {
            episodes.push(ep);
        }
    }
    episodes.sort();

    RequestHistoryEntry {
        title: if next.title.trim().is_empty() {
            prev.title
        } else {
            next.title
        },
        media_type: next.media_type,
        tmdb_id: next.tmdb_id,
        seasons,
        episodes,
        status: next.status.or(prev.status),
        date: next.date,
    }
}

fn upsert_history_entry(entries: &mut Vec<RequestHistoryEntry>, next: RequestHistoryEntry) {
    let existing = deduplicate_history(std::mem::take(entries));
    *entries = existing;
    if let Some(pos) = entries
        .iter()
        .position(|e| e.media_type == next.media_type && e.tmdb_id == next.tmdb_id)
    {
        let prev = entries.remove(pos);
        entries.push(merge_entries(prev, next));
    } else {
        entries.push(next);
    }
}

fn deduplicate_history(raw: Vec<RequestHistoryEntry>) -> Vec<RequestHistoryEntry> {
    let mut out: Vec<RequestHistoryEntry> = Vec::with_capacity(raw.len());
    for entry in raw {
        if let Some(pos) = out
            .iter()
            .position(|e| e.media_type == entry.media_type && e.tmdb_id == entry.tmdb_id)
        {
            let prev = out.remove(pos);
            out.push(merge_entries(prev, entry));
        } else {
            out.push(entry);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn saved_titles_dedup_sanitize_and_order_newest_first() {
        let dir = tempdir().unwrap();
        let store = ProfileStore::new(dir.path());

        let movie = SavedTitle {
            media_type: MediaType::Movie,
            tmdb_id: 603,
            tvdb_id: None,
            jellyfin_id: Some("jf-1".into()),
            title: "The Matrix".into(),
            subtitle: None,
            year: Some(1999),
            rating: Some(8.2),
            poster_url: Some("https://image.tmdb.org/t/p/w500/abc.jpg?token=secret".into()),
        };
        let local_poster = SavedTitle {
            media_type: MediaType::Tv,
            tmdb_id: 1396,
            tvdb_id: Some(81189),
            jellyfin_id: None,
            title: "Breaking Bad".into(),
            subtitle: None,
            year: Some(2008),
            rating: Some(8.9),
            poster_url: Some("http://127.0.0.1:8096/Items/1/Images/Primary".into()),
        };

        store.upsert_saved("user-a", movie.clone()).await.unwrap();
        let list = store.upsert_saved("user-a", local_poster).await.unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].tmdb_id, 1396);
        assert_eq!(list[0].poster_url, None);
        assert_eq!(
            list[1].poster_url.as_deref(),
            Some("https://image.tmdb.org/t/p/w500/abc.jpg")
        );

        // Re-saving movie moves it to newest without duplicating
        let list = store.upsert_saved("user-a", movie).await.unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].tmdb_id, 603);

        // Other user profile is isolated
        assert!(store.list_saved("user-b").await.unwrap().is_empty());

        let (removed, remaining) = store.remove_saved("user-a", "movie:603").await.unwrap();
        assert!(removed);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].tmdb_id, 1396);
    }

    #[tokio::test]
    async fn history_merges_seasons_and_episodes_and_records_completions() {
        let dir = tempdir().unwrap();
        let store = ProfileStore::new(dir.path());

        store
            .record_history(
                "user-a",
                RecordHistoryRequest {
                    title: "Severance".into(),
                    media_type: MediaType::Tv,
                    tmdb_id: 95396,
                    seasons: vec![],
                    episodes: vec![
                        EpisodeRef {
                            season_number: 1,
                            episode_number: 2,
                        },
                        EpisodeRef {
                            season_number: 2,
                            episode_number: 1,
                        },
                    ],
                    status: Some(RequestHistoryStatus::Requested),
                    date: Some("2026-12-29T10:00:00Z".into()),
                },
            )
            .await
            .unwrap();

        // Requesting full Season 1 absorbs S1E2 while preserving S2E1
        let entries = store
            .record_history(
                "user-a",
                RecordHistoryRequest {
                    title: "Severance".into(),
                    media_type: MediaType::Tv,
                    tmdb_id: 95396,
                    seasons: vec![1],
                    episodes: vec![],
                    status: Some(RequestHistoryStatus::Requested),
                    date: Some("2026-12-29T10:05:00Z".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].seasons, vec![1]);
        assert_eq!(
            entries[0].episodes,
            vec![EpisodeRef {
                season_number: 2,
                episode_number: 1
            }]
        );

        let updated = store
            .record_completion_across_profiles("Severance", MediaType::Tv, 95396)
            .await
            .unwrap();
        assert_eq!(updated, vec!["user-a".to_string()]);
        let after = store.list_history("user-a").await.unwrap();
        assert_eq!(after[0].status, Some(RequestHistoryStatus::Completed));

        let (marked, after_cancel) = store
            .mark_history_status("user-a", MediaType::Tv, 95396, RequestHistoryStatus::Removed)
            .await
            .unwrap();
        assert!(marked);
        assert_eq!(after_cancel[0].status, Some(RequestHistoryStatus::Removed));

        store.clear_history("user-a").await.unwrap();
        assert!(store.list_history("user-a").await.unwrap().is_empty());
    }
}
