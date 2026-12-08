use std::{
    collections::HashSet,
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
use serde::Serialize;

use super::library::normalize;

pub(super) type AlbumKey = (String, String);

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(super) struct Stamp {
    modified: SystemTime,
    bytes: u64,
    #[cfg(unix)]
    inode: (u64, u64),
}

impl Stamp {
    pub fn read(path: &Path) -> Result<Self> {
        Self::from_metadata(&fs::symlink_metadata(path)?)
    }

    pub fn from_metadata(meta: &fs::Metadata) -> Result<Self> {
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
    pub recording_id: String,
    pub artist_id: String,
    pub isrc: String,
    pub genre: String,
    pub number: u32,
    pub rate: Option<u32>,
    pub encoder: Option<String>,
    pub samples: Option<u32>,
    pub channels: Option<u8>,
    embedded_cover: u32,
    pub embedded_lyrics: bool,
}

impl Song {
    pub fn read(path: PathBuf, read_cover: bool, read_properties: bool) -> Result<Self> {
        let stamp = Stamp::read(&path)?;
        Self::read_with_stamp(path, stamp, read_cover, read_properties)
    }

    pub fn read_with_stamp(
        path: PathBuf,
        stamp: Stamp,
        read_cover: bool,
        read_properties: bool,
    ) -> Result<Self> {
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
            recording_id: values(ItemKey::MusicBrainzRecordingId)
                .next()
                .unwrap_or_default()
                .into(),
            artist_id: values(ItemKey::MusicBrainzArtistId)
                .next()
                .unwrap_or_default()
                .into(),
            isrc: values(ItemKey::Isrc).next().unwrap_or_default().into(),
            genre: text(Tag::genre).unwrap_or_default(),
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

#[derive(Default)]
pub(super) struct Counts {
    pub albums: HashSet<AlbumKey>,
    pub artists: HashSet<String>,
}

pub(super) struct SongIdentity {
    album: Option<AlbumKey>,
    artists: Vec<String>,
}

impl SongIdentity {
    pub fn from_song(song: &Song) -> Self {
        let artists = if song.artists.is_empty() {
            song.album_artist
                .iter()
                .map(|name| normalize(name))
                .collect()
        } else {
            song.artists.iter().map(|name| normalize(name)).collect()
        };
        Self {
            album: song.album_key(),
            artists,
        }
    }
}

impl Counts {
    pub fn add(&mut self, identity: &SongIdentity) {
        self.albums.extend(identity.album.iter().cloned());
        self.artists.extend(identity.artists.iter().cloned());
    }
}
