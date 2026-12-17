use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::{
    catalog::{
        Catalog, credited,
        secondary::Link as SecondaryLink,
        source::{download_source, song_link, video},
    },
    recommendations::providers::Providers,
    settings::DownloadSettings,
    store::{DownloadTrack, Store},
};

use super::{
    DownloadControl, Library, LibraryIndex, activity::TaskStatus, download_track, normalize,
};

const PREVIEW_TTL: Duration = Duration::from_secs(20 * 60);
const MAX_PREVIEWS: usize = 24;
const MAX_PENDING: usize = 16;

#[derive(Clone)]
pub(crate) struct DirectDownloads(Arc<Shared>);

struct Shared {
    jobs: Mutex<Jobs>,
    wake: Notify,
    lookups: Semaphore,
}

struct Jobs {
    next: u64,
    previews: BTreeMap<u64, (Instant, Arc<Preview>)>,
    queue: VecDeque<u64>,
    runs: BTreeMap<u64, Run>,
}

impl Default for DirectDownloads {
    fn default() -> Self {
        Self(Arc::new(Shared {
            jobs: Mutex::new(Jobs {
                next: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_micros() as u64,
                previews: BTreeMap::new(),
                queue: VecDeque::new(),
                runs: BTreeMap::new(),
            }),
            wake: Notify::new(),
            lookups: Semaphore::new(2),
        }))
    }
}

#[derive(Clone)]
pub(crate) struct Preview {
    pub title: String,
    pub settings: DownloadSettings,
    pub tracks: Vec<PlannedTrack>,
    pub warnings: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct PlannedTrack {
    key: String,
    pub item: DownloadTrack,
    pub existing: bool,
    pub existing_path: Option<std::path::PathBuf>,
    pub trial: Option<Trial>,
}

#[derive(Clone)]
pub(crate) struct Trial {
    pub owner: String,
    pub kind: crate::recommendations::model::Kind,
    pub layout: String,
    pub destination: PathBuf,
}

impl Trial {
    pub(crate) async fn record(
        &self,
        store: &Store,
        library: &Library,
        item: &DownloadTrack,
        audio: &std::path::Path,
    ) -> Result<()> {
        let stem =
            library.destination_stem(&item.album, &item.track, &item.artists, item.number)?;
        if audio.with_extension("") != stem {
            return Ok(());
        }
        let extension = audio
            .extension()
            .and_then(|ext| ext.to_str())
            .context("Unsupported recording extension")?;
        let destination = super::library::append_extension(&self.destination, extension);
        let relative = |path: &std::path::Path| -> Result<String> {
            Ok(path
                .strip_prefix(&library.root)?
                .to_str()
                .context("Unsupported recording path")?
                .into())
        };
        store
            .rec_trial(
                self.owner.clone(),
                self.kind,
                relative(audio)?,
                relative(&destination)?,
            )
            .await
    }
}

struct Run {
    state: TaskStatus,
    preview: Option<Arc<Preview>>,
    cancel: CancellationToken,
    active: bool,
    playlist: Option<String>,
    results: Vec<&'static str>,
}

#[derive(serde::Serialize)]
pub(crate) struct DownloadActivity {
    pub task: TaskStatus,
    pub cancel_id: Option<u64>,
}

impl DirectDownloads {
    pub async fn preview(
        &self,
        input: &str,
        library: &Library,
        secondary: Option<(SecondaryLink, &Providers)>,
    ) -> Result<(u64, Arc<Preview>)> {
        let _permit = self
            .0
            .lookups
            .try_acquire()
            .context("Two lookups are already in progress. Try again shortly.")?;
        let preview = Arc::new(
            tokio::time::timeout(Duration::from_secs(300), plan(input, library, secondary))
                .await
                .context("The catalog took too long to respond. Try again.")??,
        );
        let mut jobs = self.0.jobs.lock().expect("direct downloads");
        jobs.previews
            .retain(|_, (created, _)| created.elapsed() < PREVIEW_TTL);
        while jobs.previews.len() >= MAX_PREVIEWS {
            jobs.previews.pop_first();
        }
        jobs.next += 1;
        let id = jobs.next;
        jobs.previews.insert(id, (Instant::now(), preview.clone()));
        Ok((id, preview))
    }

    pub fn confirm(&self, id: u64) -> Result<()> {
        let mut jobs = self.0.jobs.lock().expect("direct downloads");
        if jobs.runs.contains_key(&id) {
            return Ok(());
        }
        ensure!(
            jobs.queue.len() < MAX_PENDING,
            "The download queue is full. Try again when a job finishes."
        );
        let (created, preview) = jobs
            .previews
            .remove(&id)
            .context("The preview expired. Look up the link again.")?;
        ensure!(
            created.elapsed() < PREVIEW_TTL,
            "The preview expired. Look up the link again."
        );
        let preview = if preview
            .tracks
            .iter()
            .any(|track| !track.item.track.available)
        {
            let mut preview = (*preview).clone();
            preview.tracks.retain(|track| track.item.track.available);
            Arc::new(preview)
        } else {
            preview
        };
        ensure!(
            !preview.tracks.is_empty(),
            "No tracks could be matched for download."
        );
        self.queue(&mut jobs, id, preview, None);
        Ok(())
    }

    pub async fn prepare_trial(&self, video: &str, library: &Library) -> Result<Preview> {
        let _permit = self.0.lookups.acquire().await?;
        tokio::time::timeout(
            Duration::from_secs(45),
            plan(
                &format!("https://music.youtube.com/watch?v={video}"),
                library,
                None,
            ),
        )
        .await
        .context("YouTube Music took too long to respond")?
    }

    pub fn playlist_active(&self, playlist: &str) -> bool {
        self.0
            .jobs
            .lock()
            .expect("direct downloads")
            .runs
            .values()
            .any(|run| run.active && run.playlist.as_deref() == Some(playlist))
    }

    pub fn queue_playlist(
        &self,
        playlist: String,
        title: String,
        settings: DownloadSettings,
        tracks: Vec<PlannedTrack>,
    ) -> Result<u64> {
        let mut jobs = self.0.jobs.lock().expect("direct downloads");
        ensure!(!tracks.is_empty(), "No tracks to download");
        ensure!(jobs.queue.len() < MAX_PENDING, "The download queue is full");
        ensure!(
            !jobs
                .runs
                .values()
                .any(|run| run.active && run.playlist.as_deref() == Some(&playlist)),
            "Playlist is already downloading"
        );
        jobs.next += 1;
        let id = jobs.next;
        self.queue(
            &mut jobs,
            id,
            Arc::new(Preview {
                title,
                settings,
                tracks,
                warnings: vec![],
            }),
            Some(playlist),
        );
        Ok(id)
    }

    fn queue(&self, jobs: &mut Jobs, id: u64, preview: Arc<Preview>, playlist: Option<String>) {
        jobs.runs.insert(
            id,
            Run {
                state: TaskStatus {
                    id: format!("download:{id}"),
                    kind: if playlist.is_some() {
                        "recommendation-download"
                    } else {
                        "download"
                    },
                    title: preview.title.clone(),
                    href: "/direct-download#download-activity".into(),
                    status: "Queued",
                    done: 0,
                    total: preview.tracks.len(),
                    fraction: None,
                    detail: None,
                },
                preview: Some(preview),
                cancel: CancellationToken::new(),
                active: true,
                playlist,
                results: Vec::new(),
            },
        );
        jobs.queue.push_back(id);
        self.0.wake.notify_one();
    }

    pub fn track_status(&self, id: u64, track: Option<usize>) -> Option<&'static str> {
        let jobs = self.0.jobs.lock().expect("direct downloads");
        let run = jobs.runs.get(&id)?;
        Some(match track {
            Some(track) if track < run.results.len() => run.results[track],
            Some(track) if run.active && track > run.results.len() => "Queued",
            _ => run.state.status,
        })
    }

    pub fn cancel(&self, id: u64) -> bool {
        let mut jobs = self.0.jobs.lock().expect("direct downloads");
        let Some(run) = jobs.runs.get_mut(&id).filter(|run| run.active) else {
            return false;
        };
        run.cancel.cancel();
        if run.state.status == "Queued" {
            run.active = false;
            run.state.status = "Cancelled";
            run.preview = None;
            jobs.queue.retain(|queued| *queued != id);
            jobs.prune();
        } else {
            run.state.status = "Cancelling";
        }
        true
    }

    pub fn activity(&self) -> Vec<DownloadActivity> {
        let jobs = self.0.jobs.lock().expect("direct downloads");
        jobs.runs
            .iter()
            .rev()
            .map(|(&id, run)| DownloadActivity {
                task: run.state.clone(),
                cancel_id: run.active.then_some(id),
            })
            .collect()
    }

    pub async fn run(self, store: Store, library: Library, mut catalog: Catalog) {
        loop {
            let next = {
                let mut jobs = self.0.jobs.lock().expect("direct downloads");
                jobs.queue.pop_front().map(|id| {
                    let run = jobs.runs.get_mut(&id).expect("queued download");
                    run.state.status = "Preparing library";
                    (
                        id,
                        run.preview.take().expect("prepared download"),
                        run.cancel.clone(),
                    )
                })
            };
            let Some((id, preview, cancel)) = next else {
                self.0.wake.notified().await;
                continue;
            };
            let mut library = library.clone();
            library.configure(preview.settings.clone());
            let result = self
                .install(id, &preview, &store, &library, &mut catalog, &cancel)
                .await;
            let mut jobs = self.0.jobs.lock().expect("direct downloads");
            let run = jobs.runs.get_mut(&id).expect("active download");
            run.active = false;
            match result {
                Ok((status, detail)) => {
                    run.state.status = if cancel.is_cancelled() {
                        "Cancelled"
                    } else {
                        status
                    };
                    run.state.detail = Some(detail);
                }
                Err(error) => {
                    run.state.status = if cancel.is_cancelled() {
                        "Cancelled"
                    } else {
                        "Failed"
                    };
                    run.state.detail =
                        (!cancel.is_cancelled()).then(|| super::download_error(&error));
                }
            }
            jobs.prune();
        }
    }

    async fn install(
        &self,
        id: u64,
        preview: &Preview,
        store: &Store,
        library: &Library,
        catalog: &mut Catalog,
        cancel: &CancellationToken,
    ) -> Result<(&'static str, String)> {
        let mut index = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("Cancelled"),
            result = LibraryIndex::default().refresh(library.root.clone()) => result?,
        };
        let (mut installed, mut existing, mut failed) = (0, 0, 0);
        let mut first_error = None;
        for (done, entry) in preview.tracks.iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            {
                let mut jobs = self.0.jobs.lock().expect("direct downloads");
                let run = jobs.runs.get_mut(&id).expect("active download");
                if cancel.is_cancelled() {
                    break;
                }
                run.state.status = "Downloading";
                run.state.detail = Some(entry.item.track.title.clone());
                run.state.fraction = None;
            }
            let mut track_library = library.clone();
            if let Some(trial) = &entry.trial {
                let mut settings = preview.settings.clone();
                settings.layout.clone_from(&trial.layout);
                track_library.configure(settings);
            }
            let result = async {
                let (audio, installed) = download_track(
                    store,
                    catalog,
                    &track_library,
                    &mut index,
                    &entry.key,
                    &entry.item,
                    DownloadControl {
                        cancel,
                        progress: &|fraction| {
                            if let Some(run) = self
                                .0
                                .jobs
                                .lock()
                                .expect("direct downloads")
                                .runs
                                .get_mut(&id)
                            {
                                run.state.fraction = Some(fraction);
                            }
                        },
                    },
                )
                .await?;
                if let Some(trial) = &entry.trial {
                    trial
                        .record(store, &track_library, &entry.item, &audio)
                        .await?;
                }
                anyhow::Ok(installed)
            }
            .await;
            let status = match result {
                Ok(was_installed) => {
                    installed += usize::from(was_installed);
                    existing += usize::from(!was_installed);
                    "Complete"
                }
                Err(_) if cancel.is_cancelled() => break,
                Err(error) => {
                    failed += 1;
                    first_error.get_or_insert_with(|| super::download_error(&error));
                    "Failed"
                }
            };
            let mut jobs = self.0.jobs.lock().expect("direct downloads");
            let run = jobs.runs.get_mut(&id).expect("active download");
            run.results.push(status);
            let state = &mut run.state;
            state.done = done + 1;
            state.fraction = None;
        }
        let mut detail =
            format!("{installed} installed · {existing} already in library · {failed} failed");
        if let Some(error) = first_error {
            detail.push_str(&format!(" · {error}"));
        }
        Ok((
            if failed == 0 {
                "Complete"
            } else if installed + existing == 0 {
                "Failed"
            } else {
                "Completed with errors"
            },
            detail,
        ))
    }
}

impl Jobs {
    fn prune(&mut self) {
        let old: Vec<_> = self
            .runs
            .iter()
            .rev()
            .filter(|(_, run)| !run.active)
            .skip(12)
            .map(|(&id, _)| id)
            .collect();
        for id in old {
            self.runs.remove(&id);
        }
    }
}

async fn plan(
    input: &str,
    library: &Library,
    secondary: Option<(SecondaryLink, &Providers)>,
) -> Result<Preview> {
    let catalog = Catalog::new()?;
    let mut found = Vec::new();
    let mut warnings = Vec::new();
    let mut unavailable = 0;
    let from_secondary = secondary.is_some();
    let title = if let Some((link, providers)) = secondary {
        let item = catalog.secondary_catalog(link, providers, false).await?;
        for mut album in item.albums {
            for (position, track) in std::mem::take(&mut album.tracks).into_iter().enumerate() {
                let artists = if track.artists.is_empty() {
                    album.artists.clone()
                } else {
                    track.artists.clone()
                };
                found.push(DownloadTrack {
                    album: album.clone(),
                    track,
                    artists,
                    number: position as u32 + 1,
                    top_rank: None,
                });
            }
        }
        item.name
    } else if let Some(video) = song_link(input) {
        let (album, track, number) = catalog.song(&video).await?;
        let title = track.title.clone();
        let artists = if track.artists.is_empty() {
            album.artists.clone()
        } else {
            track.artists.clone()
        };
        found.push(DownloadTrack {
            album,
            track,
            artists,
            number,
            top_rank: None,
        });
        title
    } else {
        let source = download_source(input).map_err(|_| {
            anyhow::anyhow!(
                "Use a YouTube Music artist or official album link, or a YouTube song link."
            )
        })?;
        let fallback = source.url();
        let selected = catalog.select(source).await?;
        let mut title = selected.name.unwrap_or(fallback);
        for (id, release) in selected.releases {
            let mut album = match catalog.album(&id, selected.playlist.as_deref()).await {
                Ok(album) => album,
                Err(error) if selected.owner.is_some() => {
                    if warnings.len() < 5 {
                        warnings.push(format!(
                            "Could not read release {id}: {}",
                            super::download_error(&error)
                        ));
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            release.fill_release_type(&mut album);
            if selected.owner.is_none() {
                title = album.title.clone();
            }
            let full = release.full
                && selected
                    .owner
                    .as_deref()
                    .is_none_or(|owner| credited(&album.artists, owner));
            let tracks = std::mem::take(&mut album.tracks);
            for (position, track) in tracks.into_iter().enumerate() {
                if (!full && release.profile_song(&track, &album).is_none())
                    || !video(&track.video)
                    || track.title.trim().is_empty()
                    || album.artists.is_empty()
                {
                    continue;
                }
                if !track.available {
                    unavailable += 1;
                    continue;
                }
                let mut artists = track.artists.clone();
                if artists.is_empty()
                    && (selected.owner.is_some()
                        || album.artists[0]
                            .name
                            .eq_ignore_ascii_case("Various Artists"))
                {
                    match catalog.track_credits(&track.video).await {
                        Ok(credits) => artists = credits,
                        Err(error) if selected.owner.is_some() => {
                            if warnings.len() < 5 {
                                warnings.push(format!(
                                    "Could not verify {}: {}",
                                    track.title,
                                    super::download_error(&error)
                                ));
                            }
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
                if selected
                    .owner
                    .as_deref()
                    .is_some_and(|owner| !credited(&artists, owner))
                {
                    continue;
                }
                if artists.is_empty() {
                    artists.clone_from(&album.artists);
                }
                found.push(DownloadTrack {
                    album: album.clone(),
                    track,
                    artists,
                    number: position as u32 + 1,
                    top_rank: None,
                });
            }
        }
        title
    };

    let index = LibraryIndex::default()
        .refresh(library.root.clone())
        .await?;
    let mut keys = HashSet::new();
    let mut tracks = Vec::new();
    for mut item in found {
        if !from_secondary && !item.track.available {
            unavailable += 1;
            continue;
        }
        item.album.tracks.clear();
        let Some(artist) = item.album.artists.first() else {
            continue;
        };
        let key = serde_json::to_string(&(
            normalize(&artist.name),
            normalize(&item.album.title),
            normalize(&item.track.title),
        ))?;
        if !keys.insert(key.clone()) {
            continue;
        }
        let dest =
            library.destination_stem(&item.album, &item.track, &item.artists, item.number)?;
        let existing_path = index
            .existing_file(&dest, &item.album, &item.track, &item.artists)
            .map(std::path::Path::to_owned);
        tracks.push(PlannedTrack {
            key,
            item,
            existing: existing_path.is_some(),
            existing_path,
            trial: None,
        });
    }
    if unavailable > 0 {
        warnings.push(format!("{unavailable} unavailable tracks were skipped."));
    }
    ensure!(
        !tracks.is_empty(),
        "The catalog returned no tracks for this link."
    );
    Ok(Preview {
        title,
        settings: library.settings.clone(),
        tracks,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommendation_tracks_share_one_playlist_task_and_keep_individual_results() -> Result<()> {
        let direct = DirectDownloads::default();
        let item: DownloadTrack = serde_json::from_value(serde_json::json!({
            "album":{"title":"Record","artists":[{"name":"Band"}],"tracks":[]},
            "track":{"title":"Song","video":"abcdefghijk","artists":[{"name":"Band"}],"available":true,"duration":180},
            "artists":[{"name":"Band"}],"number":1
        }))?;
        let track = PlannedTrack {
            key: "track".into(),
            item,
            existing: false,
            existing_path: None,
            trial: None,
        };
        let settings = DownloadSettings::new("mp3", "{song}".into())?;
        let id = direct.queue_playlist(
            "weekly".into(),
            "Discover Weekly · Downloads".into(),
            settings.clone(),
            vec![track.clone(), track.clone()],
        )?;
        assert!(
            direct
                .queue_playlist("weekly".into(), "Weekly".into(), settings, vec![track])
                .is_err()
        );
        let activity = direct.activity();
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].task.kind, "recommendation-download");
        assert_eq!(activity[0].task.total, 2);
        direct
            .0
            .jobs
            .lock()
            .unwrap()
            .runs
            .get_mut(&id)
            .unwrap()
            .results
            .push("Complete");
        assert_eq!(direct.track_status(id, Some(0)), Some("Complete"));
        assert!(direct.cancel(id));
        assert_eq!(direct.track_status(id, Some(0)), Some("Complete"));
        assert_eq!(direct.track_status(id, Some(1)), Some("Cancelled"));
        Ok(())
    }

    #[test]
    fn recommendation_confirmation_requires_one_verified_recording() -> Result<()> {
        use crate::recommendations::{model::Song, verify_recording};
        let direct = DirectDownloads::default();
        let item: DownloadTrack = serde_json::from_value(serde_json::json!({
            "album":{"title":"Record","artists":[{"name":"Band"}],"tracks":[]},
            "track":{"title":"Song","video":"abcdefghijk","artists":[{"name":"Band"}],"available":true,"duration":180},
            "artists":[{"name":"Band"}],"number":1
        }))?;
        let preview = Arc::new(Preview {
            title: "Song".into(),
            settings: DownloadSettings::new("mp3", "{artist}/{album}/{song}".into())?,
            tracks: vec![PlannedTrack {
                key: "recording".into(),
                item,
                existing: false,
                existing_path: None,
                trial: None,
            }],
            warnings: vec![],
        });
        direct
            .0
            .jobs
            .lock()
            .unwrap()
            .previews
            .insert(2, (Instant::now(), preview.clone()));
        let mut song = Song {
            title: "Other recording".into(),
            artist: "Band".into(),
            duration: 180,
            ..Default::default()
        };
        assert!(verify_recording(&preview, &song, "abcdefghijk").is_err());
        assert!(direct.activity().is_empty());
        song.title = "Song".into();
        verify_recording(&preview, &song, "abcdefghijk")?;
        direct.confirm(2)?;
        assert_eq!(direct.activity()[0].task.status, "Queued");
        Ok(())
    }
    #[test]
    fn confirmation_creates_one_job_and_cancellation_removes_it_from_the_queue() -> Result<()> {
        let direct = DirectDownloads::default();
        assert!(direct.confirm(1).is_err());
        let matched = PlannedTrack {
            key: "downloadable".into(),
            item: serde_json::from_value(serde_json::json!({
                "album":{"title":"Record","artists":[],"tracks":[]},
                "track":{"title":"Song","video":"abcdefghijk","artists":[],"available":true,"duration":180},
                "artists":[],"number":1
            }))?,
            existing: false,
            existing_path: None,
            trial: None,
        };
        let mut unmatched = matched.clone();
        unmatched.key = "unmatched".into();
        unmatched.item.track.available = false;
        unmatched.item.track.video.clear();
        let preview = Arc::new(Preview {
            title: "Preview".into(),
            settings: DownloadSettings::new("opus", "{artist}/{album}/{song}".into())?,
            tracks: vec![matched, unmatched],
            warnings: vec![],
        });
        {
            let mut jobs = direct.0.jobs.lock().unwrap();
            jobs.previews.insert(2, (Instant::now(), preview.clone()));
            jobs.previews
                .insert(3, (Instant::now() - PREVIEW_TTL, preview));
        }
        assert!(direct.confirm(3).is_err());
        assert!(direct.activity().is_empty());
        direct.confirm(2)?;
        direct.confirm(2)?;
        assert_eq!(direct.activity().len(), 1);
        assert_eq!(direct.activity()[0].task.total, 1);
        assert_eq!(direct.activity()[0].cancel_id, Some(2));
        assert!(direct.cancel(2));
        assert!(!direct.cancel(2));
        assert!(direct.0.jobs.lock().unwrap().queue.is_empty());
        assert_eq!(direct.activity()[0].task.status, "Cancelled");
        assert_eq!(direct.activity()[0].cancel_id, None);
        Ok(())
    }
}
