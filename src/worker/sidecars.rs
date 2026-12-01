use std::{fs, io::ErrorKind, path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use tokio::{process::Command, time::timeout};

use crate::catalog::{Album, Catalog, Credit, Lyrics, Track};

use super::library::{Library, normalize};

pub(super) const TIMED_LYRICS_EXTENSIONS: &[&str] = &["ttml", "yaml", "yml", "elrc", "lrc", "srt"];

fn publish(source: &Path, destination: &Path) -> Result<()> {
    match fs::hard_link(source, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error).context("Publish sidecar"),
    }
}

fn has_cover(folder: &Path) -> Result<bool> {
    for file in fs::read_dir(folder)? {
        let path = file?.path();
        if path.is_dir() {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if ["cover", "folder", "front"]
            .iter()
            .any(|name| stem.eq_ignore_ascii_case(name))
            && ["jpg", "jpeg", "png", "gif", "webp", "bmp"]
                .iter()
                .any(|kind| extension.eq_ignore_ascii_case(kind))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Library {
    pub(super) async fn save_sidecars(
        &self,
        catalog: &mut Catalog,
        audio: &Path,
        album: &Album,
        track: &Track,
        artists: &[Credit],
        in_layout: bool,
    ) {
        let options = self.settings.sidecars;
        if !options.cover && !options.lyrics {
            return;
        }
        let Some(folder) = audio.parent() else {
            return;
        };
        // A match can come from a previous layout. Avoid writes through symlinks or outside the library.
        if !folder
            .canonicalize()
            .is_ok_and(|resolved| resolved == folder && resolved.starts_with(&self.root))
            || !fs::symlink_metadata(audio).is_ok_and(|meta| meta.is_file())
        {
            return;
        }
        let uses_album_folder = in_layout
            && self
                .settings
                .layout
                .rsplit_once('/')
                .is_some_and(|(directories, _)| directories.contains("{album}"));
        let named_for_album = folder
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| normalize(name) == normalize(&album.title));
        if options.cover
            && (uses_album_folder || named_for_album)
            && let Err(error) = download_cover(catalog, album, folder).await
        {
            eprintln!("Cover for {}: {error:#}", album.title);
        }
        if options.lyrics
            && let Err(error) = download_lyrics(catalog, album, track, artists, audio, folder).await
        {
            eprintln!("Lyrics for {}: {error:#}", track.title);
        }
    }
}

async fn download_cover(catalog: &Catalog, album: &Album, folder: &Path) -> Result<()> {
    let Some(url) = &album.cover else {
        return Ok(());
    };
    if has_cover(folder)? {
        return Ok(());
    }
    let image = catalog.cover_bytes(url).await?;
    let temp = tempfile::Builder::new()
        .prefix(".audio-audit-")
        .tempdir_in(folder)?;
    let input = temp.path().join("image");
    let output = temp.path().join("cover.jpg");
    fs::write(&input, image)?;
    let converted = timeout(
        Duration::from_secs(30),
        Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-i",
            ])
            .arg(&input)
            .args([
                "-frames:v",
                "1",
                "-filter_threads",
                "1",
                "-vf",
                "scale=1024:1024:force_original_aspect_ratio=decrease:force_divisible_by=2",
                "-threads",
                "1",
                "-q:v",
                "3",
                "-update",
                "1",
            ])
            .arg(&output)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("Cover conversion timed out")??;
    if !converted.status.success() {
        bail!("Could not convert album artwork to JPEG");
    }
    publish(&output, &folder.join("cover.jpg"))
}

async fn download_lyrics(
    catalog: &mut Catalog,
    album: &Album,
    track: &Track,
    artists: &[Credit],
    audio: &Path,
    folder: &Path,
) -> Result<()> {
    for extension in TIMED_LYRICS_EXTENSIONS {
        if sidecar_exists(&audio.with_extension(extension))? {
            return Ok(());
        }
    }
    let Some(lyrics) = catalog.lyrics(album, track, artists).await? else {
        return Ok(());
    };
    write_lyrics(audio, folder, &lyrics)
}

fn sidecar_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn write_lyrics(audio: &Path, folder: &Path, lyrics: &Lyrics) -> Result<()> {
    let (extension, content) = lyrics.file();
    let destination = audio.with_extension(extension);
    if sidecar_exists(&destination)? {
        return Ok(());
    }
    let temp = tempfile::Builder::new()
        .prefix(".audio-audit-")
        .tempdir_in(folder)?;
    let pending = temp.path().join("lyrics");
    fs::write(&pending, content)?;
    publish(&pending, &destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_existing_artwork_and_sidecars() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let pending = directory.path().join("pending");
        let cover = directory.path().join("Folder.JPG");
        fs::write(&cover, b"existing")?;
        fs::write(&pending, b"replacement")?;
        assert!(has_cover(directory.path())?);
        publish(&pending, &cover)?;
        assert_eq!(fs::read(&cover)?, b"existing");
        Ok(())
    }

    #[test]
    fn publishes_synced_lyrics_alongside_existing_plain_text() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let folder = directory.path();
        let audio = folder.join("track.mp3");
        let plain = audio.with_extension("txt");
        let synced = audio.with_extension("lrc");
        fs::write(&plain, "Existing text")?;
        write_lyrics(&audio, folder, &Lyrics::Plain("Other text".into()))?;
        write_lyrics(&audio, folder, &Lyrics::Timed("[00:01.50]Line".into()))?;
        write_lyrics(
            &audio,
            folder,
            &Lyrics::Timed("[00:09.00]Other line".into()),
        )?;
        assert_eq!(fs::read_to_string(&plain)?, "Existing text");
        assert_eq!(fs::read_to_string(&synced)?, "[00:01.50]Line");
        Ok(())
    }
}
