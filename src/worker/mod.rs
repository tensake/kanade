pub(crate) mod activity;
pub(crate) mod direct;
pub(crate) mod doctor;
mod library;
mod metadata;
pub(crate) mod playback;
mod sidecars;
pub(crate) mod usage;

pub(crate) use library::Library;
use library::{LibraryIndex, normalize};

use std::{collections::HashSet, time::Duration};

use activity::{WatchActivity, WatchTask};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::{
    catalog::{
        Album, Catalog, Release, Selection, Track, credited,
        secondary::{Link as SecondaryLink, match_seed},
        source::{Source, video},
    },
    store::{DownloadTrack, ScanResult, Store, Watch},
};

#[derive(Default, Deserialize, Serialize)]
struct Baseline {
    videos: HashSet<String>,
    songs: HashSet<(String, String)>,
}

impl Baseline {
    fn record(&mut self, album: &Album, video: &str, song: &str) {
        if !video.is_empty() {
            self.videos.insert(video.to_owned());
        }
        self.songs
            .insert((normalize(&album.title), normalize(song)));
    }

    fn contains(&self, album: &Album, track: &Track) -> bool {
        self.videos
            .contains(track.soundcloud.as_deref().unwrap_or(&track.video))
            || self
                .songs
                .contains(&(normalize(&album.title), normalize(&track.title)))
    }
}

enum ScanMode {
    Count,
    Backfill,
    Capture(Baseline),
    NewOnly(Baseline),
}

#[derive(Default)]
struct Report {
    name: Option<String>,
    artwork: Option<url::Url>,
    downloaded: usize,
    skipped: usize,
    unverified: usize,
    failed: usize,
    metadata_failed: bool,
    first_error: Option<String>,
    songs: HashSet<(String, String, String)>,
    albums: HashSet<(String, String)>,
}

impl Report {
    fn fail(&mut self, item: &str, error: anyhow::Error) {
        self.failed += 1;
        if self.first_error.is_none() {
            self.first_error = Some(format!("{item}: {error:#}").chars().take(400).collect());
        }
    }

    fn count(&mut self, album: &Album, track: &Track) {
        let album_key = (normalize(&album.artists[0].name), normalize(&album.title));
        self.songs.insert((
            album_key.0.clone(),
            album_key.1.clone(),
            normalize(&track.title),
        ));
        self.albums.insert(album_key);
    }

    fn status(&self) -> String {
        let mut summary = format!(
            "{} downloaded · {} already in library · {} unverified",
            self.downloaded, self.skipped, self.unverified
        );
        if let Some(error) = &self.first_error {
            summary.push_str(&format!(" · {} failed · {error}", self.failed));
        }
        summary
    }
}

async fn scan(
    catalog: &mut Catalog,
    library: &Library,
    index: &mut LibraryIndex,
    store: &Store,
    watch: &Watch,
    mode: &mut ScanMode,
    activity: &WatchTask,
) -> Result<Report> {
    let mut secondary_albums = std::collections::BTreeMap::new();
    let secondary = SecondaryLink::parse(&watch.url);
    let from_secondary = secondary.is_some();
    let selected = if let Some(link) = secondary {
        activity.update("Fetching catalog", 0, 0, None);
        let providers = crate::recommendations::providers::Providers::new(store.clone())?;
        let fetched = tokio::time::timeout(
            Duration::from_secs(360),
            catalog.secondary_catalog(link, &providers, true),
        )
        .await
        .context("The secondary catalog lookup timed out")??;
        for (position, album) in fetched.albums.into_iter().enumerate() {
            secondary_albums.insert(position.to_string(), album);
        }
        Selection {
            owner: None,
            name: Some(fetched.name),
            artwork: fetched.artwork,
            releases: secondary_albums
                .keys()
                .map(|id| {
                    (
                        id.clone(),
                        Release {
                            full: true,
                            ..Release::default()
                        },
                    )
                })
                .collect(),
            playlist: None,
            top_songs: Default::default(),
        }
    } else {
        let source = Source::parse(&watch.url).map_err(anyhow::Error::msg)?;
        catalog.select(source).await?
    };
    *index = std::mem::take(index).refresh(library.root.clone()).await?;
    let mut seen = HashSet::new();
    let mut report = Report {
        name: selected.name,
        artwork: selected.artwork,
        ..Report::default()
    };

    let releases = selected.releases.len();
    for (done, (release_id, selection)) in selected.releases.into_iter().enumerate() {
        activity.update("Scanning releases", done, releases, None);
        let mut album = if let Some(album) = secondary_albums.remove(&release_id) {
            album
        } else {
            match catalog
                .album(&release_id, selected.playlist.as_deref())
                .await
            {
                Ok(album) => album,
                Err(error) => {
                    report.metadata_failed = true;
                    report.fail(&release_id, error);
                    continue;
                }
            }
        };
        selection.fill_release_type(&mut album);
        let owner = selected.owner.as_deref();
        if owner.is_none() && !from_secondary {
            report.name = Some(album.title.clone());
            report.artwork.clone_from(&album.cover);
        }
        let full = selection.full && owner.is_none_or(|owner| credited(&album.artists, owner));
        if album.artists.is_empty() || (!full && selection.songs.is_empty()) {
            report.unverified += 1;
            continue;
        }
        if let ScanMode::Capture(baseline) = mode {
            for (video_id, title) in &selection.songs {
                baseline.record(&album, video_id, title);
            }
        }
        let mut unmatched: HashSet<_> = selection.songs.keys().map(String::as_str).collect();

        for (index_in_album, track) in album.tracks.iter().enumerate() {
            if !full {
                let Some(song) = selection.profile_song(track, &album) else {
                    continue;
                };
                unmatched.remove(song);
            }
            if (!from_secondary && !video(&track.video)) || track.title.trim().is_empty() {
                report.unverified += 1;
                continue;
            }
            if let ScanMode::Capture(baseline) = mode {
                baseline.record(
                    &album,
                    track.soundcloud.as_deref().unwrap_or(&track.video),
                    &track.title,
                );
            }
            let mut artists = track.artists.clone();
            if let Some(owner) = owner {
                if artists.is_empty() && track.available {
                    match catalog.track_credits(&track.video).await {
                        Ok(credits) => artists = credits,
                        Err(error) => {
                            report.metadata_failed = true;
                            report.fail(&track.title, error);
                            continue;
                        }
                    }
                }
                if !credited(&artists, owner) {
                    report.unverified += 1;
                    continue;
                }
            }
            report.count(&album, track);
            let number = index_in_album as u32 + 1;
            if artists.is_empty() {
                if album
                    .artists
                    .first()
                    .is_some_and(|credit| credit.name.eq_ignore_ascii_case("Various Artists"))
                {
                    match catalog.track_credits(&track.video).await {
                        Ok(credits) => artists = credits,
                        Err(error) => {
                            report.metadata_failed = true;
                            report.fail(&track.title, error);
                            continue;
                        }
                    }
                }
                if artists.is_empty() {
                    artists.clone_from(&album.artists);
                }
            }
            let key = serde_json::to_string(&(
                normalize(&album.artists[0].name),
                normalize(&album.title),
                normalize(&track.title),
            ))?;
            let item = DownloadTrack {
                album: Album {
                    release: album.release.clone(),
                    title: album.title.clone(),
                    artists: album.artists.clone(),
                    tracks: vec![],
                    cover: album.cover.clone(),
                    thumbnail: album.thumbnail.clone(),
                },
                track: track.clone(),
                artists: artists.clone(),
                number,
                top_rank: selection
                    .profile_song(track, &album)
                    .and_then(|video| selected.top_songs.get(video))
                    .or_else(|| selected.top_songs.get(&track.video))
                    .copied(),
            };
            let read_only = matches!(mode, ScanMode::Count | ScanMode::Capture(_))
                || matches!(mode, ScanMode::NewOnly(baseline) if baseline.contains(&album, track));
            let dest = library.destination_stem(&album, track, &artists, number);
            let in_library = dest
                .as_ref()
                .is_ok_and(|dest| index.exists(dest, &album, track, &artists));
            let auto_download = !read_only && track.available && dest.is_ok() && !in_library;
            if !store
                .observe_track(watch, key.clone(), &item, auto_download)
                .await?
            {
                return Ok(report);
            };
            seen.insert(key.clone());
            let dest = match dest {
                Ok(path) => path,
                Err(_) if read_only || !track.available => continue,
                Err(error) => {
                    report.fail(&track.title, error);
                    continue;
                }
            };
            if in_library {
                report.skipped += 1;
                store
                    .remember_install(&key, index.existing_file(&dest, &album, track, &artists))
                    .await?;
                if !read_only
                    && (library.settings.sidecars.cover || library.settings.sidecars.lyrics)
                    && let Some(audio) = index.sidecar_file(&dest, &album, track, &artists)
                {
                    library
                        .save_sidecars(
                            catalog,
                            audio,
                            &album,
                            track,
                            &artists,
                            audio.parent() == dest.parent(),
                        )
                        .await;
                }
                continue;
            }
        }
        if !full {
            report.unverified += unmatched.len();
        }
    }
    if !report.metadata_failed {
        store.catalog_complete(watch, seen).await?;
    }
    let total = store.automatic_download_count(watch.id).await?;
    let mut done = 0;
    while let Some((id, key, payload, title)) = store.claim_automatic_track(watch).await? {
        activity.update("Downloading", done, total, Some(title.clone()));
        let result =
            download_payload(store, catalog, library, index, &key, &payload, activity).await;
        finish_download(store, id, result.as_ref().err().map(download_error)).await;
        done += 1;
        match result {
            Ok(true) => report.downloaded += 1,
            Ok(false) => report.skipped += 1,
            Err(error) => report.fail(&title, error),
        }
    }
    Ok(report)
}

async fn scan_watch(
    store: &Store,
    watch: &Watch,
    catalog: &mut Catalog,
    library: &mut Library,
    index: &mut LibraryIndex,
    activity: &WatchTask,
) -> Result<ScanResult> {
    let mut mode = if watch.count_only {
        ScanMode::Count
    } else if !watch.new_only {
        ScanMode::Backfill
    } else if let Some(value) = &watch.baseline {
        ScanMode::NewOnly(serde_json::from_str(value).context("Read saved release baseline")?)
    } else {
        ScanMode::Capture(Baseline::default())
    };
    library.configure(store.download_settings().await?);
    let report = scan(catalog, library, index, store, watch, &mut mode, activity).await?;
    let success = report.failed == 0;
    let mut status = if watch.preview {
        if success {
            "Information cached".to_owned()
        } else {
            report.status()
        }
    } else if !watch.enabled {
        "Paused".to_owned()
    } else if watch.count_only && success {
        watch.status.clone()
    } else {
        report.status()
    };
    let baseline = match mode {
        ScanMode::Capture(baseline) if success => {
            status = format!(
                "Watching for new songs · {} existing videos recorded",
                baseline.videos.len()
            );
            Some(serde_json::to_string(&baseline)?)
        }
        _ => None,
    };
    Ok(ScanResult {
        status,
        success,
        source_name: report.name,
        artwork: report.artwork.map(Into::into),
        baseline,
        counts: (!report.metadata_failed)
            .then_some((report.songs.len() as i64, report.albums.len() as i64)),
    })
}

async fn download_requested(
    store: &Store,
    catalog: &mut Catalog,
    library: &mut Library,
    index: &mut LibraryIndex,
    key: &str,
    payload: &str,
    activity: &WatchTask,
) -> Result<()> {
    library.configure(store.download_settings().await?);
    *index = std::mem::take(index).refresh(library.root.clone()).await?;
    let item: DownloadTrack = serde_json::from_str(payload)?;
    activity.update("Downloading", 0, 1, Some(item.track.title.clone()));
    download_watch_item(store, catalog, library, index, key, &item, activity).await?;
    Ok(())
}

async fn download_payload(
    store: &Store,
    catalog: &mut Catalog,
    library: &Library,
    index: &mut LibraryIndex,
    key: &str,
    payload: &str,
    activity: &WatchTask,
) -> Result<bool> {
    let item = serde_json::from_str(payload)?;
    download_watch_item(store, catalog, library, index, key, &item, activity).await
}

async fn download_watch_item(
    store: &Store,
    catalog: &mut Catalog,
    library: &Library,
    index: &mut LibraryIndex,
    key: &str,
    item: &DownloadTrack,
    activity: &WatchTask,
) -> Result<bool> {
    download_track(
        store,
        catalog,
        library,
        index,
        key,
        item,
        DownloadControl {
            cancel: &CancellationToken::new(),
            progress: &|fraction| activity.fraction(fraction),
        },
    )
    .await
    .map(|(_, installed)| installed)
}

struct DownloadControl<'a> {
    cancel: &'a CancellationToken,
    progress: &'a (dyn Fn(f64) + Sync),
}

async fn download_track(
    store: &Store,
    catalog: &mut Catalog,
    library: &Library,
    index: &mut LibraryIndex,
    key: &str,
    item: &DownloadTrack,
    control: DownloadControl<'_>,
) -> Result<(std::path::PathBuf, bool)> {
    let DownloadTrack {
        album,
        track,
        artists,
        number,
        ..
    } = item;
    let cancel = control.cancel;
    anyhow::ensure!(
        track.available
            && (video(&track.video)
                || track
                    .soundcloud
                    .as_deref()
                    .and_then(SecondaryLink::soundcloud_track)
                    .is_some()),
        "Track is unavailable"
    );
    let dest = library.destination_stem(album, track, artists, *number)?;
    let trial = dest
        .strip_prefix(&library.root)?
        .starts_with(crate::recommendations::trials::DIR);
    let install_guard = tokio::select! {
        biased;
        _ = cancel.cancelled() => anyhow::bail!("Cancelled"),
        guard = library.installs.lock() => guard,
    };
    let file_exists = |path: &std::path::Path| {
        path.starts_with(&library.root)
            && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
    };
    let recorded = store
        .installed_path(key.to_owned())
        .await?
        .filter(|path| file_exists(path));
    let existing = recorded
        .as_deref()
        .or_else(|| {
            index
                .existing_file(&dest, album, track, artists)
                .filter(|path| file_exists(path))
        })
        .map(std::path::Path::to_owned)
        .or_else(|| library::audio_at_stem(&dest));
    if let Some(existing) = existing {
        if recorded.is_none() && !trial {
            store.remember_install(key, Some(&existing)).await?;
        }
        drop(install_guard);
        if let Some(audio) = index
            .sidecar_file(&dest, album, track, artists)
            .filter(|audio| *audio == existing)
        {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {},
                _ = library.save_sidecars(catalog, audio, album, track, artists, audio.parent() == dest.parent()) => {},
            }
        }
        return Ok((existing, false));
    }
    let install = async {
        match library
            .install(&dest, album, track, artists, *number, control.progress)
            .await
        {
            Err(error) if track.soundcloud.is_some() => {
                let providers = crate::recommendations::providers::Providers::new(store.clone())?;
                let mut seed = match_seed(track, &album.title);
                if seed.duration == 0
                    && let Some(link) = track.soundcloud.as_deref().and_then(SecondaryLink::parse)
                    && let Ok(catalog) = catalog.secondary_catalog(link, &providers, false).await
                    && let Some(metadata) = catalog
                        .albums
                        .first()
                        .and_then(|album| album.tracks.first())
                {
                    seed.duration = metadata.duration.unwrap_or_default();
                    seed.title.clone_from(&metadata.title);
                }
                let matched = providers
                    .yt_match_secondary(&seed)
                    .await
                    .context("SoundCloud failed and YouTube Music could not be searched")?;
                let Some(matched) = matched else {
                    eprintln!("SoundCloud download failed for {}: {error:#}", track.title);
                    anyhow::bail!("No match found");
                };
                let mut fallback = track.clone();
                fallback.soundcloud = None;
                fallback.video = matched.video;
                library
                    .install(&dest, album, &fallback, artists, *number, control.progress)
                    .await
            }
            result => result,
        }
    };
    let (audio, installed) = tokio::select! {
        biased;
        _ = cancel.cancelled() => anyhow::bail!("Cancelled"),
        installed = install => installed?,
    };
    if !trial {
        store.remember_install(key, Some(&audio)).await?;
    }
    drop(install_guard);
    index.add(&audio, album, track, artists);
    if installed {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {},
            _ = library.save_sidecars(catalog, &audio, album, track, artists, true) => {},
        }
    }
    Ok((audio, installed))
}

fn download_error(error: &anyhow::Error) -> String {
    format!("{error:#}").chars().take(400).collect()
}

async fn finish_download(store: &Store, id: i64, error: Option<String>) {
    while let Err(error) = store.finish_track(id, error.clone()).await {
        eprintln!("Save download result: {error:#}");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

pub async fn run(
    store: Store,
    wake: std::sync::Arc<Notify>,
    mut catalog: Catalog,
    mut library: Library,
    activity: WatchActivity,
) {
    let mut index = LibraryIndex::default();
    loop {
        match store.claim_track().await {
            Ok(Some((id, watch, key, payload))) => {
                let name = store
                    .watch(watch)
                    .await
                    .ok()
                    .flatten()
                    .map_or_else(|| "Watch".into(), |watch| watch.display_name());
                let task = activity.start(watch, name, "Preparing library");
                let error = download_requested(
                    &store,
                    &mut catalog,
                    &mut library,
                    &mut index,
                    &key,
                    &payload,
                    &task,
                )
                .await
                .err()
                .as_ref()
                .map(download_error);
                finish_download(&store, id, error).await;
                continue;
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("Claim requested download: {error:#}");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        }
        match store.claim().await {
            Ok(Some(watch)) => {
                let task = activity.start(watch.id, watch.display_name(), "Looking up catalog");
                let result = scan_watch(
                    &store,
                    &watch,
                    &mut catalog,
                    &mut library,
                    &mut index,
                    &task,
                )
                .await
                .unwrap_or_else(|error| ScanResult {
                    status: format!("Scan failed: {error:#}")
                        .chars()
                        .take(500)
                        .collect(),
                    success: false,
                    source_name: None,
                    artwork: None,
                    baseline: None,
                    counts: None,
                });
                if !result.success {
                    eprintln!("watch {}: {}", watch.id, result.status);
                }
                loop {
                    match store.finish(watch.clone(), result.clone()).await {
                        Ok(()) => break,
                        Err(error) => {
                            eprintln!("Save scan result: {error:#}");
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                    }
                }
            }
            Ok(None) => {
                tokio::select! {
                    _ = wake.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {},
                }
            }
            Err(error) => {
                eprintln!("Claim scheduled watch: {error:#}");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

pub async fn run_doctor(
    store: Store,
    wake: std::sync::Arc<Notify>,
    mut catalog: Catalog,
    library: Library,
    doctor: doctor::Doctor,
) {
    loop {
        if !doctor.run_next(&library, &mut catalog, &store).await {
            wake.notified().await;
        }
    }
}
