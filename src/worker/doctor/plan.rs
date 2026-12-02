use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use crate::settings::{AudioFormat, render_layout};
use crate::store::SidecarRetries;
use anyhow::{Context, Result, bail};

use super::{Options, Run, Status, files, refine};
use crate::worker::{
    library::{audio_path, library_entries, normalize},
    metadata::{AlbumKey, Counts, SongIdentity},
    sidecars::TIMED_LYRICS_EXTENSIONS,
};

pub(super) use crate::worker::metadata::{Song, Stamp};
type DuplicateKey = (AlbumKey, String, u32, u8);
pub(super) const COVER_MIN: u32 = 600;

impl Song {
    fn duplicate_key(&self) -> Option<DuplicateKey> {
        Some((
            self.album_key()?,
            normalize(self.title.as_deref()?),
            self.samples?,
            self.channels?,
        ))
    }

    fn missing_tags(&self, options: &Options, has_lyrics: bool) -> bool {
        (options.layout.is_some()
            && (self.folder_artist().is_none() || self.album.is_none() || self.title.is_none()))
            || ((options.cover || options.deduplicate) && self.album_key().is_none())
            || (options.deduplicate && self.title.is_none())
            || (options.lyrics
                && !has_lyrics
                && (self.artists.is_empty() || self.title.is_none() || self.duration.is_none()))
    }
}

pub(super) struct TrackPlan {
    pub song: Song,
    pub destination: PathBuf,
    pub convert: bool,
    pub cover: bool,
    pub lyrics: bool,
    has_lyrics: bool,
    deferred_sidecars: bool,
    fingerprint: Option<String>,
    duplicate_checked: bool,
    pub folder_cover: Option<(PathBuf, u32)>,
    pub duplicate_of: Option<PathBuf>,
    pub conflict: bool,
}

impl TrackPlan {
    pub(super) fn needs_work(&self) -> bool {
        self.destination != self.song.path
            || self.convert
            || self.cover
            || self.lyrics
            || self.duplicate_of.is_some()
    }
}

pub(super) struct Plan {
    pub options: Options,
    pub tracks: Vec<TrackPlan>,
}

fn fingerprint_candidates(tracks: &mut [TrackPlan], run: &Run) -> Result<()> {
    let mut groups = HashMap::<DuplicateKey, Vec<usize>>::new();
    for (index, item) in tracks.iter().enumerate() {
        run.check_cancelled()?;
        if let Some(key) = item.song.duplicate_key() {
            groups.entry(key).or_default().push(index);
        }
    }
    let mut candidates = Vec::new();
    for indices in groups.into_values() {
        if indices.len() == 1 {
            tracks[indices[0]].duplicate_checked = true;
        } else {
            candidates.extend(indices);
        }
    }
    candidates.sort_unstable();
    if candidates.is_empty() {
        return Ok(());
    }
    run.update(|status| status.duplicate_candidates = candidates.len());

    // Decode only possible matches, with a fixed ceiling on concurrent FFmpeg processes.
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4);
    tokio::runtime::Handle::current().block_on(async {
        let mut candidates = candidates.into_iter();
        let mut active = tokio::task::JoinSet::new();
        loop {
            run.check_cancelled()?;
            while active.len() < workers {
                let Some(index) = candidates.next() else {
                    break;
                };
                let path = tracks[index].song.path.clone();
                active.spawn(async move { (index, files::fingerprint(&path).await) });
            }
            let finished = tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return Err(super::Cancelled.into()),
                finished = active.join_next() => finished,
            };
            let Some(finished) = finished else { break };
            let (index, result) = finished?;
            match result {
                Ok(hash) => {
                    tracks[index].fingerprint = Some(hash);
                    tracks[index].duplicate_checked = true;
                }
                Err(error) => run.error(
                    Some(&tracks[index].song.path),
                    error.context("Inspect audio for duplicates"),
                ),
            }
            run.update(|status| status.fingerprinted += 1);
        }
        Ok(())
    })
}

fn paths(root: &Path, run: &Run, mut report: impl FnMut(walkdir::Error)) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in library_entries(root) {
        run.check_cancelled()?;
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.depth() > 0 => {
                report(error);
                continue;
            }
            Err(error) => return Err(error).context("Open music directory"),
        };
        if entry.file_type().is_file() && audio_path(entry.path()) {
            paths.push(entry.into_path());
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

fn destination(root: &Path, options: &Options, song: &Song) -> Result<PathBuf> {
    let suffix = options
        .format
        .map(AudioFormat::extension)
        .map(std::ffi::OsStr::new)
        .or_else(|| song.path.extension())
        .context("Missing audio extension")?;
    if let Some(layout) = &options.layout
        && let (Some(artist), Some(album), Some(title)) =
            (song.folder_artist(), &song.album, &song.title)
    {
        let relative = render_layout(layout, artist, album, title, song.number)?;
        if relative.components().any(|part| {
            part.as_os_str()
                .to_string_lossy()
                .starts_with(".audio-audit-")
        }) {
            bail!("Folder layout uses a reserved name");
        }
        let mut path = root.join(relative).into_os_string();
        path.push(".");
        path.push(suffix);
        return Ok(path.into());
    }
    Ok(song.path.with_extension(suffix))
}

pub(super) fn analyze(
    root: &Path,
    options: Options,
    run: &Run,
    selected: Option<Vec<PathBuf>>,
    retries: &SidecarRetries,
) -> Result<Plan> {
    let scoped = selected.is_some();
    let paths = if let Some(mut selected) = selected {
        selected.retain(|path| {
            if run.cancel.is_cancelled() {
                return false;
            }
            path.strip_prefix(root).is_ok_and(|relative| {
                relative.components().all(|part| {
                    matches!(part, std::path::Component::Normal(name)
                    if !name.to_string_lossy().starts_with(".audio-audit-"))
                })
            }) && audio_path(path)
                && fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
                && path.canonicalize().is_ok_and(|resolved| resolved == *path)
        });
        run.check_cancelled()?;
        selected.sort_unstable();
        selected.dedup();
        selected
    } else {
        paths(root, run, |error| {
            let path = error.path().map(Path::to_owned);
            run.error(path.as_deref(), error.into());
        })?
    };
    run.update(|status| status.songs = paths.len());
    let mut totals = Counts::default();
    let mut songs = Vec::with_capacity(paths.len());
    let mut folders = HashMap::<PathBuf, HashSet<Option<AlbumKey>>>::new();
    for path in paths {
        run.check_cancelled()?;
        match Song::read(
            path.clone(),
            options.cover || options.layout.is_some() || options.deduplicate,
            options.bitrate.is_some() || options.lyrics || options.deduplicate,
        ) {
            Ok(song) => {
                totals.add(&SongIdentity::from_song(&song));
                folders
                    .entry(path.parent().unwrap_or(root).to_owned())
                    .or_default()
                    .insert(song.album_key());
                songs.push(song);
            }
            Err(error) => {
                folders
                    .entry(path.parent().unwrap_or(root).to_owned())
                    .or_default()
                    .insert(None);
                run.error(Some(&path), error);
            }
        }
        run.update(|status| status.analyzed += 1);
    }

    let mut artwork = HashMap::new();
    let mut tracks = Vec::with_capacity(songs.len());
    for song in songs {
        run.check_cancelled()?;
        let destination = match destination(root, &options, &song) {
            Ok(path) => path,
            Err(error) => {
                run.error(Some(&song.path), error);
                continue;
            }
        };
        let convert = options.format.is_some_and(|format| {
            !song
                .path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(format.extension()))
                || options.bitrate.is_some_and(|rate| {
                    let target = u32::from(rate);
                    let tolerance = match format {
                        AudioFormat::Mp3 => 1,
                        AudioFormat::Opus => 3,
                        _ => target / 10,
                    };
                    song.encoder.as_deref() != Some(&super::bitrate_encoder(rate))
                        && !song
                            .rate
                            .is_some_and(|actual| actual.abs_diff(target) <= tolerance)
                })
        });
        let folder = song.path.parent().unwrap_or(root);
        let folder_cover = if !scoped
            && (options.cover || options.deduplicate || destination.parent() != Some(folder))
            && song.album.is_some()
            && folders
                .get(folder)
                .is_some_and(|keys| keys.len() == 1 && !keys.contains(&None))
        {
            artwork
                .entry(folder.to_owned())
                .or_insert_with(|| refine::folder_cover(folder))
                .clone()
        } else {
            None
        };
        let cover = options.cover
            && song.album_key().is_some()
            && song.cover_size(folder_cover.as_ref()) < COVER_MIN;
        let has_lyrics = song.embedded_lyrics
            || (options.lyrics || options.deduplicate)
                && TIMED_LYRICS_EXTENSIONS.iter().chain(&["txt"]).any(|ext| {
                    fs::symlink_metadata(song.path.with_extension(ext))
                        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
                });
        let lyrics = options.lyrics
            && !has_lyrics
            && !song.artists.is_empty()
            && song.title.is_some()
            && song.duration.is_some();
        let (defer_cover, defer_lyrics) = if cover || lyrics {
            serde_json::to_vec(&song.stamp)
                .map_or((false, false), |stamp| retries.for_song(&song.path, &stamp))
        } else {
            (false, false)
        };
        tracks.push(TrackPlan {
            song,
            destination,
            convert,
            cover: cover && !defer_cover,
            lyrics: lyrics && !defer_lyrics,
            has_lyrics,
            deferred_sidecars: (cover && defer_cover) || (lyrics && defer_lyrics),
            folder_cover,
            fingerprint: None,
            duplicate_checked: false,
            duplicate_of: None,
            conflict: false,
        });
    }

    // Keep the canonical path where possible, then prefer the copy with existing lyrics and art.
    tracks.sort_by_key(|item| {
        (
            item.destination != item.song.path,
            !item.has_lyrics,
            std::cmp::Reverse(item.song.cover_size(item.folder_cover.as_ref())),
            item.convert,
        )
    });
    if options.deduplicate {
        fingerprint_candidates(&mut tracks, run)?;
    }
    let mut keepers = HashMap::new();
    let mut destinations = HashMap::<PathBuf, usize>::new();
    for item in &mut tracks {
        run.check_cancelled()?;
        if let (Some(hash), Some(identity)) = (&item.fingerprint, item.song.duplicate_key()) {
            let key = (hash.clone(), identity);
            let keeper = keepers.entry(key).or_insert_with(|| item.song.path.clone());
            if *keeper != item.song.path {
                item.duplicate_of = Some(keeper.clone());
                continue;
            }
        }
        *destinations.entry(item.destination.clone()).or_default() += 1;
    }

    let mut planned_albums = HashSet::new();
    for item in &mut tracks {
        run.check_cancelled()?;
        if item.duplicate_of.is_none()
            && item.destination != item.song.path
            && (destinations[&item.destination] > 1 || item.destination.symlink_metadata().is_ok())
        {
            item.conflict = true;
            run.error(
                Some(&item.song.path),
                anyhow::anyhow!(
                    "Destination conflicts with another file: {}",
                    item.destination.display()
                ),
            );
        }
    }
    let mut summary = Status {
        albums: totals.albums.len(),
        artists: totals.artists.len(),
        ..Status::default()
    };
    for item in &tracks {
        run.check_cancelled()?;
        if item.conflict {
            continue;
        }
        let missing =
            item.song.missing_tags(&options, item.has_lyrics) && item.duplicate_of.is_none();
        summary.missing_tags += usize::from(missing);
        summary.deferred_sidecars +=
            usize::from(item.deferred_sidecars && item.duplicate_of.is_none());
        if !item.needs_work() {
            let dedup_checked = !options.deduplicate || item.duplicate_checked;
            summary.optimized += usize::from(!missing && dedup_checked && !item.deferred_sidecars);
            continue;
        }
        summary.planned += 1;
        planned_albums.extend(item.song.album_key());
        if item.duplicate_of.is_some() {
            summary.duplicates += 1;
        } else {
            summary.moves += usize::from(
                item.destination.with_extension("") != item.song.path.with_extension(""),
            );
            summary.conversions += usize::from(item.convert);
            summary.covers += usize::from(item.cover);
            summary.lyrics += usize::from(item.lyrics);
        }
    }
    summary.planned_albums = planned_albums.len();
    run.update(|status| {
        status.albums = summary.albums;
        status.artists = summary.artists;
        status.planned = summary.planned;
        status.planned_albums = summary.planned_albums;
        status.optimized = summary.optimized;
        status.missing_tags = summary.missing_tags;
        status.deferred_sidecars = summary.deferred_sidecars;
        status.duplicates = summary.duplicates;
        status.moves = summary.moves;
        status.conversions = summary.conversions;
        status.covers = summary.covers;
        status.lyrics = summary.lyrics;
    });
    Ok(Plan { options, tracks })
}
