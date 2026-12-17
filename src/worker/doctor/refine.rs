use std::{
    collections::HashMap,
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use tokio::time::timeout;

use crate::{
    catalog::{Album, Catalog, Credit, Lyrics, Track},
    store::Store,
    worker::library::normalize,
};

use super::{
    Run,
    files::{ffmpeg, run, stage_file},
    plan::{COVER_MIN, Stamp, TrackPlan},
};

const COVER_LIMIT: u64 = 8 * 1024 * 1024;
const MISSING_SIDECAR_RETRY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const FAILED_LOOKUP_RETRY: Duration = Duration::from_secs(60 * 60);

pub(super) fn picture_size(picture: &Picture) -> u32 {
    PictureInformation::from_picture(picture).map_or(0, |info| info.width.min(info.height))
}

fn picture(mut bytes: &[u8]) -> Result<Picture> {
    let mut picture = Picture::from_reader(&mut bytes)?;
    picture.set_pic_type(PictureType::CoverFront);
    Ok(picture)
}

pub(super) fn read_picture(path: &Path) -> Result<Picture> {
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "Expected a regular cover file"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(COVER_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= COVER_LIMIT,
        "Cover is larger than 8 MiB"
    );
    picture(&bytes)
}

pub(super) fn folder_cover_path(path: &Path) -> bool {
    path.file_stem()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            ["cover", "folder", "front"]
                .iter()
                .any(|stem| name.eq_ignore_ascii_case(stem))
        })
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["jpg", "jpeg", "png"]
                    .iter()
                    .any(|kind| ext.eq_ignore_ascii_case(kind))
            })
}

pub(super) fn folder_cover(path: &Path) -> Option<(PathBuf, u32)> {
    fs::read_dir(path)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !folder_cover_path(&path) {
                return None;
            }
            let size = picture_size(&read_picture(&path).ok()?);
            (size > 0).then_some((path, size))
        })
        .max_by(|left, right| (left.1, &left.0).cmp(&(right.1, &right.0)))
}

#[derive(Default)]
pub(super) struct Updates {
    pub cover: Option<Picture>,
    pub lyrics: Option<Lyrics>,
    pub unresolved: bool,
    pub cover_retry: Option<Duration>,
    pub lyrics_retry: Option<Duration>,
}

pub(super) type CoverCache = HashMap<(String, String), Result<Option<Picture>, String>>;

pub(super) async fn refine(
    item: &TrackPlan,
    catalog: &mut Catalog,
    cache: &mut CoverCache,
    store: &Store,
    run: &Run,
) -> Updates {
    let song = &item.song;
    let mut cover = None;
    let mut lyrics = None;
    let mut cover_retry = None;
    let mut lyrics_retry = None;
    let mut cover_preservation_failed = false;
    let watched = if item.cover || item.lyrics {
        match store.metadata_for_path(&song.path).await {
            Ok(watched) => watched.filter(|item| {
                song.title
                    .as_deref()
                    .is_some_and(|title| normalize(title) == normalize(&item.track.title))
                    && song
                        .album
                        .as_deref()
                        .is_some_and(|album| normalize(album) == normalize(&item.album.title))
                    && {
                        let joined = item
                            .artists
                            .iter()
                            .map(|credit| credit.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        song.artists.iter().any(|artist| {
                            normalize(artist) == normalize(&joined)
                                || item
                                    .artists
                                    .iter()
                                    .any(|credit| normalize(artist) == normalize(&credit.name))
                        })
                    }
            }),
            Err(error) => {
                run.error(Some(&song.path), error.context("Read watch metadata"));
                None
            }
        }
    } else {
        None
    };
    if item.cover
        && let Some(key) = song.album_key()
    {
        if cache.len() >= 24 && !cache.contains_key(&key) {
            cache.clear();
        }
        let artwork = if let Some(previous) = cache.get(&key) {
            previous.clone()
        } else {
            let mut result = Ok(None);
            if let Some(url) = watched.as_ref().and_then(|item| item.album.cover.as_ref()) {
                result = catalog
                    .doctor_watch_cover(url)
                    .await
                    .and_then(|bytes| picture(&bytes))
                    .map(Some);
            }
            if !matches!(&result, Ok(Some(cover)) if picture_size(cover) >= COVER_MIN) {
                match catalog
                    .doctor_cover(
                        song.album_artist
                            .as_deref()
                            .or_else(|| song.folder_artist())
                            .unwrap_or_default(),
                        song.album.as_deref().unwrap_or_default(),
                    )
                    .await
                    .and_then(|image| image.map(|bytes| picture(&bytes)).transpose())
                {
                    Ok(Some(candidate)) if !matches!(&result, Ok(Some(cover)) if picture_size(cover) >= picture_size(&candidate)) => {
                        result = Ok(Some(candidate))
                    }
                    Err(error) if matches!(result, Ok(None)) => result = Err(error),
                    _ => {}
                }
            }
            let result = result.map_err(|error| format!("{error:#}"));
            cache.insert(key, result.clone());
            result
        };
        match artwork {
            Ok(Some(candidate))
                if picture_size(&candidate) > song.cover_size(item.folder_cover.as_ref()) =>
            {
                if picture_size(&candidate) < COVER_MIN {
                    cover_retry = Some(MISSING_SIDECAR_RETRY);
                }
                cover = Some(candidate);
            }
            Ok(_) => cover_retry = Some(MISSING_SIDECAR_RETRY),
            Err(error) => {
                cover_retry = Some(FAILED_LOOKUP_RETRY);
                run.error(Some(&song.path), anyhow::anyhow!("Cover lookup: {error}"));
            }
        }
    }
    if cover.is_none()
        && song.path.parent() != item.destination.parent()
        && let Some((path, size)) = &item.folder_cover
        && *size > song.cover_size(None)
    {
        match read_picture(path) {
            Ok(picture) => cover = Some(picture),
            Err(error) => {
                cover_preservation_failed = true;
                run.error(Some(&song.path), error.context("Preserve local cover"));
            }
        }
    }
    if item.lyrics {
        let artists: Vec<_> = song
            .artists
            .iter()
            .map(|name| Credit {
                name: name.clone(),
                id: None,
            })
            .collect();
        let album = Album {
            release: Default::default(),
            title: song.album.clone().unwrap_or_default(),
            artists: vec![],
            tracks: vec![],
            cover: None,
            thumbnail: None,
        };
        let track = Track {
            soundcloud: None,
            video: watched
                .as_ref()
                .map(|item| item.track.video.clone())
                .unwrap_or_default(),
            title: song.title.clone().unwrap_or_default(),
            artists: artists.clone(),
            available: true,
            duration: song.duration,
        };
        match timeout(
            Duration::from_secs(90),
            catalog.lyrics(&album, &track, &artists),
        )
        .await
        {
            Ok(Ok(Some(value))) => lyrics = Some(value),
            Ok(Ok(None)) => lyrics_retry = Some(MISSING_SIDECAR_RETRY),
            Ok(Err(error)) => {
                lyrics_retry = Some(FAILED_LOOKUP_RETRY);
                run.error(Some(&song.path), error.context("Lyrics lookup"));
            }
            Err(error) => {
                lyrics_retry = Some(FAILED_LOOKUP_RETRY);
                run.error(
                    Some(&song.path),
                    anyhow::Error::from(error).context("Lyrics lookup"),
                );
            }
        }
    }
    Updates {
        cover,
        lyrics,
        unresolved: cover_preservation_failed || cover_retry.is_some() || lyrics_retry.is_some(),
        cover_retry,
        lyrics_retry,
    }
}

pub(super) fn save_lyrics(audio: &Path, lyrics: &Lyrics) -> Result<()> {
    let parent = audio.parent().context("Missing lyrics directory")?;
    let (extension, content) = lyrics.file();
    let path = audio.with_extension(extension);
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    output.write_all(content.as_bytes())?;
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            output.persist_noclobber(path)?;
        }
        Ok(meta) if meta.is_file() && meta.len() == 0 => {
            output.persist(path)?;
        }
        Ok(_) => bail!("Lyrics destination already exists"),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(super) async fn upgrade_folder_cover(path: &Path, cover: &Picture) -> Result<()> {
    let original = Stamp::read(path)?;
    let previous = picture_size(&read_picture(path)?);
    if previous >= COVER_MIN || previous >= picture_size(cover) {
        return Ok(());
    }
    let (stage, output) = stage_file(
        path.parent().context("Missing cover directory")?,
        path,
        None,
    )?;
    let png = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
    if cover.mime_type() == Some(if png { &MimeType::Png } else { &MimeType::Jpeg }) {
        fs::write(&output, cover.data())?;
    } else {
        let input = stage.path().join("source");
        fs::write(&input, cover.data())?;
        let mut command = ffmpeg(&input);
        command
            .args(["-frames:v", "1", "-threads", "1", "-update", "1"])
            .arg(&output);
        run(command, 30).await?;
    }
    fs::set_permissions(&output, fs::metadata(path)?.permissions())?;
    ensure!(
        Stamp::read(path)? == original,
        "Album cover changed during optimization"
    );
    fs::rename(output, path)?;
    Ok(())
}
