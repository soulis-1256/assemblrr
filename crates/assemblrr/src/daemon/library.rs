//! Bridge changes made outside Assemblrr (including Seerr's Delete Files)
//! through Jellyfin before invalidating clients. Never infer a file deletion
//! from a missing Seerr request or a temporarily unreachable service.

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use assemblrr_core::services::{JellyfinClient, ReqwestSeerrClient};
use assemblrr_protocol::WsEvent;
use tracing::warn;

use super::state::AppState;

use notify::{
    event::{AccessKind, AccessMode, CreateKind, ModifyKind, RemoveKind},
    Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
};
use tokio::sync::watch;
use walkdir::WalkDir;

const MARKER: &str = ".assemblrr-library";
const ROOTS: [&str; 2] = ["media/movies", "media/tv"];

fn video(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mkv"
            | "mp4"
            | "avi"
            | "m4v"
            | "mov"
            | "webm"
            | "mpeg"
            | "mpg"
            | "wmv"
            | "ts"
            | "m2ts"
            | "flv"
            | "ogm"
            | "vob"
            | "iso"
            | "strm"
            | "m2v"
            | "mts"
    )
}

fn relevant(event: &Event) -> bool {
    if event.need_rescan() {
        return true;
    }
    match event.kind {
        // Ignore playback reads and metadata-only writes from other services.
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => {}
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_)) => return false,
        EventKind::Remove(RemoveKind::Folder) | EventKind::Create(CreateKind::Folder) => {
            return true
        }
        EventKind::Modify(ModifyKind::Name(_)) if event.paths.iter().any(|p| p.is_dir()) => {
            return true
        }
        _ => {}
    }
    event.paths.iter().any(|p| video(p))
}

// Coalesce bursts into one timestamp. The watch stays active while Jellyfin
// scans, so a change during the scan can require another pass.
struct LibraryWatch {
    watcher: Option<RecommendedWatcher>,
    changed: watch::Receiver<SystemTime>,
    next_walk: Instant,
    last_walk: SystemTime,
}

impl LibraryWatch {
    fn new(media: &Path) -> Self {
        let (tx, changed) = watch::channel(SystemTime::UNIX_EPOCH);
        let handler = move |result: notify::Result<Event>| match result {
            Ok(event) if relevant(&event) => {
                tx.send_replace(SystemTime::now());
            }
            Err(e) => warn!("Library notification error: {e}"),
            _ => {}
        };
        let watcher =
            RecommendedWatcher::new(handler, Config::default().with_follow_symlinks(false))
                .and_then(|mut watcher| {
                    for root in ROOTS {
                        watcher.watch(&media.join(root), RecursiveMode::Recursive)?;
                    }
                    Ok(watcher)
                })
                .map_err(|e| warn!("Using periodic library checks: {e}"))
                .ok();
        Self {
            watcher,
            changed,
            next_walk: Instant::now(),
            last_walk: SystemTime::UNIX_EPOCH,
        }
    }

    async fn last_change(&mut self, media: &Path) -> Option<SystemTime> {
        // Don't initiate a scan if either mount is missing.
        let new_event = self.changed.has_changed().unwrap_or(false);
        let mut latest = *self.changed.borrow_and_update();
        let now = SystemTime::now();
        for root in ROOTS {
            let dir = media.join(root);
            let metadata = tokio::fs::metadata(&dir).await.ok()?;
            if !metadata.is_dir() {
                return None;
            }
            // Catch the first import into a previously unused library.
            if new_event && !tokio::fs::try_exists(dir.join(MARKER)).await.ok()? {
                self.next_walk = Instant::now();
            }
            let modified = metadata.modified().ok()?;
            if modified <= now {
                latest = latest.max(modified);
            }
        }
        // Recover changes made offline, missed notifications and network mounts.
        if Instant::now() >= self.next_walk {
            let path = media.to_owned();
            self.last_walk = tokio::task::spawn_blocking(move || nested_change(&path))
                .await
                .ok()?;
            self.next_walk =
                Instant::now() + Duration::from_secs(if self.watcher.is_some() { 300 } else { 30 });
        }
        Some(latest.max(self.last_walk))
    }
}

fn nested_change(media: &Path) -> SystemTime {
    let now = SystemTime::now();
    let mut latest = SystemTime::UNIX_EPOCH;
    for root in ROOTS {
        let dir = media.join(root);
        let marker = dir.join(MARKER);
        let mut marked = marker.exists();
        for entry in WalkDir::new(&dir)
            .follow_root_links(false)
            .into_iter()
            .flatten()
        {
            let is_video = entry.file_type().is_file() && video(entry.path());
            if !is_video && !entry.file_type().is_dir() {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if let Ok(time) = metadata.modified() {
                if time <= now {
                    latest = latest.max(time);
                }
            }
            // Jellyfin skips completely empty roots to protect offline drives.
            // Mark only a populated root, never an empty mount point. The marker
            // stays on the media drive when its last title is removed.
            if !marked && is_video && metadata.len() > 0 {
                marked = true;
                match std::fs::File::create_new(&marker) {
                    Ok(_) => latest = SystemTime::now(),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => warn!("Could not mark library {}: {e}", dir.display()),
                }
            }
        }
    }
    latest
}

#[derive(Default)]
struct ScanTracker {
    last_completed: Option<SystemTime>,
    next_refresh: Option<Instant>,
    saw_busy: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Wait,
    Scan,
    Publish,
}

impl ScanTracker {
    fn observe(
        &mut self,
        changed: SystemTime,
        completed: Option<SystemTime>,
        now: Instant,
    ) -> Action {
        if completed.is_none_or(|start| start < changed) {
            // Remember an outdated baseline, including on daemon startup.
            self.last_completed = completed;
            if self.next_refresh.is_none_or(|retry| now >= retry) {
                self.next_refresh = Some(now + Duration::from_secs(30));
                return Action::Scan;
            }
            return Action::Wait;
        }
        let was_pending = self.next_refresh.take().is_some() || self.saw_busy;
        self.saw_busy = false;
        let new_scan = self.last_completed.is_some() && self.last_completed != completed;
        self.last_completed = completed;
        if was_pending || new_scan {
            Action::Publish
        } else {
            Action::Wait
        }
    }
}

pub(super) async fn watch(state: Arc<AppState>) {
    let mut tracker = ScanTracker::default();
    let mut current = None;
    let mut sync_due = None;
    loop {
        tokio::time::sleep(Duration::from_secs(4)).await;
        let Some(cfg) = state.current_config().await.filter(|c| c.installed) else {
            continue;
        };
        let Some(token) = cfg.read_jellyfin_api_key() else {
            continue;
        };
        let jf = state.clients.read().await.jellyfin.clone();
        if current
            .as_ref()
            .is_none_or(|(old, _)| !Arc::ptr_eq(old, &jf))
        {
            let dir = cfg.paths.media_dir.clone();
            let Ok(watch) = tokio::task::spawn_blocking(move || LibraryWatch::new(&dir)).await
            else {
                continue;
            };
            current = Some((jf.clone(), watch));
            tracker = ScanTracker::default();
            sync_due = None;
        }
        let Some((_, watch)) = current.as_mut() else {
            continue;
        };
        let Some(changed) = watch.last_change(&cfg.paths.media_dir).await else {
            continue;
        };
        let Ok(status) = jf.library_scan_status(&token).await else {
            continue;
        };
        if status.busy {
            tracker.saw_busy = true;
            continue;
        }
        let now = Instant::now();
        match tracker.observe(changed, status.completed_start, now) {
            Action::Scan => {
                if let Err(e) = jf.trigger_library_refresh_safe(&token).await {
                    warn!("Could not refresh Jellyfin: {e}");
                }
                continue;
            }
            Action::Publish => {
                state.events.publish(WsEvent::LibraryChanged {});
                sync_due.get_or_insert(now);
            }
            Action::Wait => {}
        }
        if sync_due.is_some_and(|due| now >= due) && tracker.next_refresh.is_none() {
            let Some(key) = cfg.read_seerr_api_key() else {
                continue;
            };
            let seerr = ReqwestSeerrClient::new(&cfg.endpoints.seerr_url);
            sync_due = match seerr.reconcile_library(&key).await {
                Ok(()) => None,
                Err(e) => {
                    warn!("Could not reconcile Seerr, retrying in 60s: {e}");
                    Some(Instant::now() + Duration::from_secs(60))
                }
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nested_episode_deletion_and_movie_replacement_are_seen_without_a_root_change() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path();
        let episode = media.join("media/tv/Show/Season 1/Episode.mkv");
        let movie = media.join("media/movies/Title/Movie.mp4");
        for file in [&episode, &movie] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "old").unwrap();
        }
        let mut watcher = LibraryWatch::new(media);
        assert!(watcher.last_change(media).await.is_some());
        // The fallback walk works even if the native OS watcher is unavailable.
        if watcher.watcher.is_some() {
            watcher.changed.borrow_and_update();
            std::fs::remove_file(&episode).unwrap();
            tokio::time::timeout(Duration::from_secs(5), watcher.changed.changed())
                .await
                .unwrap()
                .unwrap();
            std::fs::write(&movie, "replacement").unwrap();
            tokio::time::timeout(Duration::from_secs(5), watcher.changed.changed())
                .await
                .unwrap()
                .unwrap();
        }
        let newer = SystemTime::now() - Duration::from_secs(5);
        for entry in WalkDir::new(media).into_iter().flatten() {
            if let Ok(f) = std::fs::File::open(entry.path()) {
                let _ = f.set_modified(newer - Duration::from_secs(30));
            }
        }
        std::fs::File::options()
            .write(true)
            .open(&movie)
            .unwrap()
            .set_modified(newer)
            .unwrap();
        assert!(nested_change(media) >= newer - Duration::from_secs(1));
        std::fs::remove_dir_all(media.join("media/tv")).unwrap();
        assert!(watcher.last_change(media).await.is_none());
    }

    #[test]
    fn marker_survives_last_deletion_but_does_not_follow_a_disconnected_drive() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path();
        let root = media.join(ROOTS[0]);
        std::fs::create_dir_all(&root).unwrap();
        let marker = root.join(MARKER);
        nested_change(media);
        assert!(!marker.exists());
        let video = root.join("Film.mkv");
        std::fs::write(&video, "movie").unwrap();
        nested_change(media);
        std::fs::remove_file(video).unwrap();
        nested_change(media);
        assert!(marker.is_file());
        std::fs::rename(&root, media.join("detached")).unwrap();
        std::fs::create_dir(&root).unwrap();
        nested_change(media);
        assert!(!marker.exists());
        assert!(!media.join(ROOTS[1]).exists());
    }

    #[test]
    fn ignores_playback_and_subtitle_writes() {
        assert!(!relevant(
            &Event::new(EventKind::Access(AccessKind::Open(AccessMode::Read)))
                .add_path("video.mkv".into())
        ));
        assert!(!relevant(
            &Event::new(EventKind::Create(CreateKind::File)).add_path("video.srt".into())
        ));
        assert!(relevant(
            &Event::new(EventKind::Remove(RemoveKind::File)).add_path("episode.MKV".into())
        ));
    }

    #[test]
    fn deletion_during_scan_requires_a_newer_successful_scan() {
        let mut tracker = ScanTracker::default();
        let now = Instant::now();
        let t = SystemTime::UNIX_EPOCH;
        let sec = Duration::from_secs(1);
        assert_eq!(tracker.observe(t, Some(t), now), Action::Wait);
        assert_eq!(tracker.observe(t + sec, Some(t), now), Action::Scan);
        assert_eq!(tracker.observe(t + sec, None, now), Action::Wait);
        assert_eq!(
            tracker.observe(t + sec, Some(t), now + 31 * sec),
            Action::Scan
        );
        assert_eq!(
            tracker.observe(t + sec, Some(t + 2 * sec), now),
            Action::Publish
        );
        assert_eq!(
            tracker.observe(t + sec, Some(t + 2 * sec), now),
            Action::Wait
        );
        assert_eq!(
            tracker.observe(t + sec, Some(t + 3 * sec), now),
            Action::Publish
        );
    }

    #[test]
    fn startup_recovers_deletion_while_daemon_was_offline() {
        let mut tracker = ScanTracker::default();
        let now = Instant::now();
        let changed = SystemTime::now();
        assert_eq!(
            tracker.observe(changed, Some(SystemTime::UNIX_EPOCH), now),
            Action::Scan
        );
        assert_eq!(
            tracker.observe(changed, Some(changed), now),
            Action::Publish
        );
    }
}
