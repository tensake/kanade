use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result, bail};
use lofty::{
    config::ParseOptions,
    file::{AudioFile, TaggedFileExt},
    picture::{PictureInformation, PictureType},
    probe::Probe,
    tag::{Accessor, ItemKey, Tag},
};

use crate::settings::{AudioFormat, render_layout};

use super::{Options, Overview, Run, Status, files, refine};
use crate::worker::{
    library::{audio_path, library_entries, normalize},
    sidecars::TIMED_LYRICS_EXTENSIONS,
};

type AlbumKey = (String, String);
pub(super) const COVER_MIN: u32 = 600;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Stamp {
    modified: SystemTime,
    bytes: u64,
    #[cfg(unix)]
    inode: (u64, u64),
}

impl Stamp {
    pub fn read(path: &Path) -> Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() {
            bail!("Expected a regular file");
        }
        Ok(Self {
            modified: meta.modified()?,
            bytes: meta.len(),
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino())
            },
        })
    }
}

pub(super) struct Song {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub artists: Vec<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub duration: Option<u64>,
    number: u32,
    rate: Option<u32>,
    encoder: Option<String>,
    samples: Option<u32>,
    channels: Option<u8>,
    embedded_cover: u32,
    embedded_lyrics: bool,
    fingerprint: Option<String>,
}

impl Song {
    fn read(path: PathBuf, read_cover: bool, read_properties: bool) -> Result<Self> {
        let stamp = Stamp::read(&path)?;
        let mut options = ParseOptions::new();
        options.read_cover_art(read_cover);
        options.read_properties(read_properties);
        let file = Probe::open(&path)?
            .guess_file_type()?
            .options(options)
            .read()
            .context("Read audio metadata")?;
        let tags = || file.primary_tag().into_iter().chain(file.tags());
        let text = |accessor: fn(&Tag) -> Option<std::borrow::Cow<'_, str>>| {
            tags()
                .filter_map(accessor)
                .map(|text| text.trim().to_owned())
                .find(|value| !value.is_empty())
        };
        let values = |key| {
            tags()
                .flat_map(move |tag| tag.get_strings(key))
                .filter(|value| !value.trim().is_empty())
        };
        let mut artists: Vec<_> = values(ItemKey::TrackArtists)
            .map(str::trim)
            .map(str::to_owned)
            .collect();
        if artists.is_empty() {
            artists.extend(
                values(ItemKey::TrackArtist)
                    .map(str::trim)
                    .map(str::to_owned),
            );
        }
        let mut seen = HashSet::new();
        artists.retain(|artist| seen.insert(normalize(artist)));
        let properties = file.properties();
        let embedded_cover = tags()
            .flat_map(Tag::pictures)
            .filter(|picture| {
                matches!(
                    picture.pic_type(),
                    PictureType::CoverFront | PictureType::Other
                )
            })
            .filter_map(|pic| PictureInformation::from_picture(pic).ok())
            .map(|info| info.width.min(info.height))
            .max()
            .unwrap_or_default();
        Ok(Self {
            path,
            stamp,
            artists,
            album_artist: values(ItemKey::AlbumArtist)
                .next()
                .map(|name| name.trim().to_owned()),
            album: text(Tag::album),
            title: text(Tag::title),
            number: tags().find_map(Tag::track).unwrap_or(0),
            rate: properties.audio_bitrate(),
            encoder: values(ItemKey::EncoderSoftware)
                .chain(values(ItemKey::EncoderSettings))
                .find(|value| value.starts_with("Audio Audit ("))
                .map(str::to_owned),
            samples: properties.sample_rate(),
            channels: properties.channels(),
            duration: Some(properties.duration().as_secs()).filter(|&seconds| seconds > 0),
            embedded_cover,
            embedded_lyrics: values(ItemKey::Lyrics).next().is_some(),
            fingerprint: None,
        })
    }

    pub fn folder_artist(&self) -> Option<&str> {
        self.album_artist
            .as_deref()
            .filter(|name| !name.eq_ignore_ascii_case("Various Artists"))
            .or_else(|| self.artists.first().map(String::as_str))
            .or(self.album_artist.as_deref())
    }

    pub fn album_key(&self) -> Option<AlbumKey> {
        Some((
            normalize(
                self.album_artist
                    .as_deref()
                    .or_else(|| self.folder_artist())?,
            ),
            normalize(self.album.as_deref()?),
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

    pub fn cover_size(&self, folder_cover: Option<&(PathBuf, u32)>) -> u32 {
        self.embedded_cover
            .max(folder_cover.map_or(0, |(_, size)| *size))
    }

    pub fn verify(&self) -> Result<()> {
        let parent = self.path.parent().context("Missing source directory")?;
        if parent.canonicalize()? != parent || Stamp::read(&self.path)? != self.stamp {
            bail!("File changed after analysis. Analyze the library again.");
        }
        Ok(())
    }
}

pub(super) struct TrackPlan {
    pub song: Song,
    pub destination: PathBuf,
    pub convert: bool,
    pub cover: bool,
    pub lyrics: bool,
    has_lyrics: bool,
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

fn paths(
    root: &Path,
    run: Option<&Run>,
    mut report: impl FnMut(walkdir::Error),
) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in library_entries(root) {
        if let Some(run) = run {
            run.check_cancelled()?;
        }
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

#[derive(Default)]
struct Counts {
    albums: HashSet<AlbumKey>,
    artists: HashSet<String>,
}

impl Counts {
    fn add(&mut self, song: &Song) {
        self.albums.extend(song.album_key());
        self.artists
            .extend(song.artists.iter().map(|name| normalize(name)));
        if song.artists.is_empty() {
            self.artists
                .extend(song.album_artist.as_deref().map(normalize));
        }
    }
}

pub(super) fn overview(root: &Path) -> Result<Overview> {
    let mut unreadable = 0;
    let paths = paths(root, None, |_| unreadable += 1)?;
    let mut counts = Counts::default();
    let songs = paths.len();
    for path in paths {
        match Song::read(path, false, false) {
            Ok(song) => counts.add(&song),
            Err(_) => unreadable += 1,
        }
    }
    Ok(Overview {
        songs,
        albums: counts.albums.len(),
        artists: counts.artists.len(),
        unreadable,
    })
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
        paths(root, Some(run), |error| {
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
            true,
        ) {
            Ok(mut song) => {
                if options.deduplicate && song.title.is_some() && song.album_key().is_some() {
                    let fingerprint = files::fingerprint(&song.path, run);
                    run.check_cancelled()?;
                    match fingerprint {
                        Ok(hash) => song.fingerprint = Some(hash),
                        Err(error) => {
                            run.error(Some(&path), error.context("Inspect audio for duplicates"))
                        }
                    }
                }
                totals.add(&song);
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
        tracks.push(TrackPlan {
            song,
            destination,
            convert,
            cover,
            lyrics,
            has_lyrics,
            folder_cover,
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
    let mut keepers = HashMap::new();
    let mut destinations = HashMap::<PathBuf, usize>::new();
    for item in &mut tracks {
        run.check_cancelled()?;
        if let (Some(hash), Some(album), Some(title), Some(samples), Some(channels)) = (
            &item.song.fingerprint,
            item.song.album_key(),
            &item.song.title,
            item.song.samples,
            item.song.channels,
        ) {
            let key = (hash.clone(), album, normalize(title), samples, channels);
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
        if !item.needs_work() {
            let dedup_checked = !options.deduplicate
                || (item.song.fingerprint.is_some()
                    && item.song.samples.is_some()
                    && item.song.channels.is_some());
            summary.optimized += usize::from(!missing && dedup_checked);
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
        status.duplicates = summary.duplicates;
        status.moves = summary.moves;
        status.conversions = summary.conversions;
        status.covers = summary.covers;
        status.lyrics = summary.lyrics;
    });
    Ok(Plan { options, tracks })
}
