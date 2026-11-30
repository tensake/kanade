mod library;

pub(crate) use library::Library;
use library::{LibraryIndex, normalize};

use std::{collections::HashSet, time::Duration};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::{
    catalog::{
        Album, Catalog, Track, credited,
        source::{Source, video},
    },
    store::{ScanResult, Store, Watch},
};

#[derive(Default, Deserialize, Serialize)]
struct Baseline {
    videos: HashSet<String>,
    songs: HashSet<(String, String)>,
}

impl Baseline {
    fn record(&mut self, album: &Album, video: &str, song: &str) {
        self.videos.insert(video.to_owned());
        self.songs
            .insert((normalize(&album.title), normalize(song)));
    }

    fn contains(&self, album: &Album, track: &Track) -> bool {
        self.videos.contains(&track.video)
            || self
                .songs
                .contains(&(normalize(&album.title), normalize(&track.title)))
    }
}

enum ScanMode {
    Backfill,
    Capture(Baseline),
    NewOnly(Baseline),
}

#[derive(Default)]
struct Report {
    name: Option<String>,
    downloaded: usize,
    skipped: usize,
    unverified: usize,
    failed: usize,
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

    fn synced(&mut self, album: &Album, track: &Track) {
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
    catalog: &Catalog,
    library: &Library,
    index: &mut LibraryIndex,
    src: Source,
    mode: &mut ScanMode,
) -> Result<Report> {
    let selected = catalog.select(src).await?;
    if !matches!(mode, ScanMode::Capture(_)) {
        *index = std::mem::take(index).refresh(library.root.clone()).await?;
    }
    let mut report = Report {
        name: selected.name,
        ..Report::default()
    };

    for (release_id, selection) in selected.releases {
        let album = match catalog
            .album(&release_id, selected.playlist.as_deref())
            .await
        {
            Ok(album) => album,
            Err(error) => {
                report.fail(&release_id, error);
                continue;
            }
        };
        let owner = selected.owner.as_deref();
        if owner.is_none() {
            report.name = Some(album.title.clone());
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
            if !video(&track.video) || track.title.trim().is_empty() {
                report.unverified += 1;
                continue;
            }
            match mode {
                ScanMode::Capture(baseline) => {
                    baseline.record(&album, &track.video, &track.title);
                    continue;
                }
                ScanMode::NewOnly(baseline) if baseline.contains(&album, track) => continue,
                _ => {}
            }
            if !track.available {
                report.unverified += 1;
                continue;
            }
            let number = index_in_album as u32 + 1;
            let mut artists = track.artists.clone();
            if let Some(owner) = owner {
                if artists.is_empty() {
                    // For an owned release, existing files need no second metadata lookup.
                    if full
                        && library
                            .destination(&album, track, &[], number)
                            .is_ok_and(|dest| index.exists(&dest, &album, track, &[]))
                    {
                        report.skipped += 1;
                        report.synced(&album, track);
                        continue;
                    }
                    match catalog.track_credits(&track.video).await {
                        Ok(credits) => artists = credits,
                        Err(error) => {
                            report.fail(&track.title, error);
                            continue;
                        }
                    }
                }
                if !credited(&artists, owner) {
                    report.unverified += 1;
                    continue;
                }
            } else if artists.is_empty() {
                if album
                    .artists
                    .first()
                    .is_some_and(|credit| credit.name.eq_ignore_ascii_case("Various Artists"))
                {
                    match catalog.track_credits(&track.video).await {
                        Ok(credits) => artists = credits,
                        Err(error) => {
                            report.fail(&track.title, error);
                            continue;
                        }
                    }
                }
                if artists.is_empty() {
                    artists.clone_from(&album.artists);
                }
            }
            let dest = match library.destination(&album, track, &artists, number) {
                Ok(path) => path,
                Err(error) => {
                    report.fail(&track.title, error);
                    continue;
                }
            };
            if index.exists(&dest, &album, track, &artists) {
                report.skipped += 1;
                report.synced(&album, track);
                continue;
            }
            match library
                .install(&dest, &album, track, &artists, number)
                .await
            {
                Ok(installed) => {
                    if installed {
                        report.downloaded += 1
                    } else {
                        report.skipped += 1
                    }
                    index.add(&dest, &album, track, &artists);
                    report.synced(&album, track);
                }
                Err(error) => report.fail(&track.title, error),
            }
        }
        if !full {
            report.unverified += unmatched.len();
        }
    }
    Ok(report)
}

async fn scan_watch(
    store: &Store,
    watch: &Watch,
    catalog: &Catalog,
    library: &mut Library,
    index: &mut LibraryIndex,
) -> Result<ScanResult> {
    let src = Source::parse(&watch.url).map_err(anyhow::Error::msg)?;
    let mut mode = if !watch.new_only {
        ScanMode::Backfill
    } else if let Some(value) = &watch.baseline {
        ScanMode::NewOnly(serde_json::from_str(value).context("Read saved release baseline")?)
    } else {
        ScanMode::Capture(Baseline::default())
    };
    library.configure(store.download_settings().await?);
    let report = scan(catalog, library, index, src, &mut mode).await?;
    let success = report.failed == 0;
    let mut status = report.status();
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
        baseline,
        counts: success.then_some((report.songs.len() as i64, report.albums.len() as i64)),
    })
}

pub async fn run(
    store: Store,
    wake: std::sync::Arc<Notify>,
    catalog: Catalog,
    mut library: Library,
    interval: i64,
) {
    let mut index = LibraryIndex::default();
    loop {
        match store.claim().await {
            Ok(Some(watch)) => {
                let result = scan_watch(&store, &watch, &catalog, &mut library, &mut index)
                    .await
                    .unwrap_or_else(|error| ScanResult {
                        status: format!("Scan failed: {error:#}")
                            .chars()
                            .take(500)
                            .collect(),
                        success: false,
                        source_name: None,
                        baseline: None,
                        counts: None,
                    });
                if !result.success {
                    eprintln!("watch {}: {}", watch.id, result.status);
                }
                let delay = if result.success {
                    interval
                } else {
                    interval.min(900)
                };
                loop {
                    match store.finish(watch.clone(), result.clone(), delay).await {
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
