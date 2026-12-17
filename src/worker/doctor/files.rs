use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use lofty::{
    config::{ParseOptions, WriteOptions},
    file::TaggedFileExt,
    picture::{Picture, PictureType},
    probe::Probe,
    tag::{ItemKey, Tag, TagExt, TagType},
};
use serde::{Deserialize, Serialize};
use tokio::{process::Command, time::timeout};

use super::{
    Cancelled, Options, Run,
    plan::{Plan, Song, Stamp, TrackPlan},
    refine::{CoverCache, Updates, folder_cover_path, refine, save_lyrics, upgrade_folder_cover},
};
use crate::{
    catalog::Catalog,
    settings::AudioFormat,
    store::Store,
    worker::{
        library::{audio_path, music_directory},
        sidecars::TIMED_LYRICS_EXTENSIONS,
    },
};

const DUPLICATES: &str = ".kanade-doctor-duplicates";
const SIDECAR_LIMIT: u64 = 8 * 1024 * 1024;

pub(super) fn ffmpeg(path: &Path) -> Command {
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(path);
    command
}

pub(super) async fn run(mut command: Command, seconds: u64) -> Result<Output> {
    let program = command.as_std().get_program().to_owned();
    let output = timeout(
        Duration::from_secs(seconds),
        command.kill_on_drop(true).output(),
    )
    .await
    .with_context(|| format!("{} timed out", program.to_string_lossy()))?
    .with_context(|| format!("Run {}", program.to_string_lossy()))?;
    if !output.status.success() {
        bail!(
            "{}: {}",
            program.to_string_lossy(),
            String::from_utf8_lossy(&output.stderr)
                .trim()
                .chars()
                .take(300)
                .collect::<String>()
        );
    }
    Ok(output)
}

#[derive(Deserialize)]
struct Streams {
    streams: Vec<Stream>,
}

#[derive(Deserialize)]
struct Stream {
    codec_type: String,
    disposition: Disposition,
}

#[derive(Deserialize)]
struct Disposition {
    attached_pic: u8,
}

async fn check_streams(path: &Path) -> Result<()> {
    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-show_entries",
            "stream=codec_type:stream_disposition=attached_pic",
            "-of",
            "json",
            "-i",
        ])
        .arg(path);
    let report: Streams = serde_json::from_slice(&run(command, 20).await?.stdout)?;
    ensure!(
        report
            .streams
            .iter()
            .filter(|stream| stream.codec_type == "audio")
            .count()
            == 1
            && report
                .streams
                .iter()
                .all(|stream| stream.codec_type == "audio" || stream.disposition.attached_pic == 1),
        "Expected one audio stream and optional cover art"
    );
    Ok(())
}

pub(super) async fn fingerprint(path: &Path) -> Result<String> {
    check_streams(path).await?;
    let mut command = ffmpeg(path);
    command.args([
        "-map",
        "0:a:0",
        "-c:a",
        "pcm_f64le",
        "-f",
        "hash",
        "-hash",
        "sha256",
        "-",
    ]);
    let output = run(command, 120).await?;
    let hash = String::from_utf8(output.stdout)?;
    ensure!(
        hash.trim()
            .strip_prefix("SHA256=")
            .is_some_and(|hex| hex.len() == 64),
        "Missing audio fingerprint"
    );
    Ok(hash)
}

fn tags(path: &Path) -> Result<lofty::file::TaggedFile> {
    let mut options = ParseOptions::new();
    options.read_properties(false);
    Ok(Probe::open(path)?
        .guess_file_type()?
        .options(options)
        .read()?)
}

async fn convert(
    source: &Path,
    output: &Path,
    format: AudioFormat,
    bitrate: Option<u16>,
) -> Result<()> {
    check_streams(source).await?;
    let mut command = ffmpeg(source);
    command.args([
        "-map",
        "0:a:0",
        "-map_metadata",
        "0",
        "-map_chapters",
        "-1",
        "-threads",
        "1",
    ]);
    match format {
        AudioFormat::Original => bail!("Select an output format to convert audio"),
        AudioFormat::Flac => {
            command.args(["-c:a", "flac"]);
        }
        AudioFormat::Mp3 => {
            command.args(["-c:a", "libmp3lame"]);
        }
        AudioFormat::M4a => {
            command.args(["-c:a", "aac"]);
        }
        AudioFormat::Opus => {
            command.args(["-c:a", "libopus", "-vbr", "off"]);
        }
    }
    if format != AudioFormat::Flac {
        let default = if format == AudioFormat::Opus {
            128
        } else {
            192
        };
        command.args(["-b:a", &format!("{}k", bitrate.unwrap_or(default))]);
    }
    command.arg(output);
    run(command, 900).await?;
    Ok(())
}

fn write_tags(
    output: &Path,
    source: &Path,
    format: Option<AudioFormat>,
    bitrate: Option<u16>,
    cover: Option<Picture>,
) -> Result<()> {
    let mut file = tags(output)?;
    let mut tag = file
        .primary_tag()
        .cloned()
        .unwrap_or_else(|| Tag::new(file.file_type().primary_tag_type()));
    if let Some(format) = format {
        let original = tags(source)?;
        let kind = match format {
            AudioFormat::Original => tag.tag_type(),
            AudioFormat::Mp3 => TagType::Id3v2,
            AudioFormat::M4a => TagType::Mp4Ilst,
            AudioFormat::Flac | AudioFormat::Opus => TagType::VorbisComments,
        };
        if tag.tag_type() != kind {
            tag.re_map(kind);
        }
        let mut keys = HashSet::new();
        for original in original.primary_tag().into_iter().chain(original.tags()) {
            for item in original.items().filter(|item| {
                !matches!(
                    item.key(),
                    ItemKey::EncoderSoftware | ItemKey::EncoderSettings
                )
            }) {
                if keys.insert(item.key()) {
                    tag.remove_key(item.key());
                }
                // Preserve distinct values without repeating the primary tag.
                if !tag.items().any(|stored| stored == item) {
                    tag.push(item.clone());
                }
            }
            for picture in original.pictures() {
                if !tag.pictures().contains(picture) {
                    tag.push_picture(picture.clone());
                }
            }
        }
    }
    if let (Some(format), Some(rate)) = (format, bitrate) {
        tag.remove_key(ItemKey::EncoderSoftware);
        tag.remove_key(ItemKey::EncoderSettings);
        let key = if format == AudioFormat::Mp3 {
            ItemKey::EncoderSettings
        } else {
            ItemKey::EncoderSoftware
        };
        ensure!(
            tag.insert_text(key, super::bitrate_encoder(rate)),
            "Could not record the requested bitrate"
        );
    }
    if let Some(cover) = cover {
        tag.remove_picture_type(PictureType::CoverFront);
        tag.remove_picture_type(PictureType::Other);
        tag.push_picture(cover);
    }
    tag.save_to_path(output, WriteOptions::default())
        .context("Preserve or update audio tags")?;
    file = tags(output)?;
    ensure!(
        file.primary_tag().is_some() || tag.item_count() == 0 && tag.pictures().is_empty(),
        "Output tags could not be read"
    );
    Ok(())
}

pub(super) fn stage_file(
    parent: &Path,
    source: &Path,
    extension: Option<&std::ffi::OsStr>,
) -> Result<(tempfile::TempDir, PathBuf)> {
    let stage = tempfile::Builder::new()
        .prefix(".kanade-doctor-")
        .tempdir_in(parent)?;
    let mut path = stage.path().join("audio");
    if let Some(extension) = extension {
        path.set_extension(extension);
    } else if let Some(extension) = source.extension() {
        path.set_extension(extension);
    }
    Ok((stage, path))
}

fn publish_move(source: &Path, destination: &Path) -> Result<()> {
    match fs::hard_link(source, destination) {
        Err(error) if error.kind() == ErrorKind::CrossesDevices => {
            let (stage, staged) = stage_file(
                destination.parent().context("Missing destination folder")?,
                source,
                None,
            )?;
            fs::copy(source, &staged)?;
            fs::File::open(&staged)?.sync_all()?;
            fs::hard_link(&staged, destination)?;
            drop(stage);
        }
        result => result?,
    }
    if let Err(error) = fs::remove_file(source) {
        // The original is intact; leave no second published path on a failed move.
        let _ = fs::remove_file(destination);
        return Err(error.into());
    }
    Ok(())
}

fn copy_lyrics(source: &Path, destination: &Path, keep_existing: bool) -> Result<Vec<PathBuf>> {
    if source.with_extension("") == destination.with_extension("") {
        return Ok(Vec::new());
    }
    let parent = destination.parent().context("Missing lyrics destination")?;
    let mut copied = Vec::new();
    for extension in TIMED_LYRICS_EXTENSIONS.iter().chain(&["txt"]) {
        let old = source.with_extension(extension);
        let new = destination.with_extension(extension);
        let metadata = match fs::symlink_metadata(&old) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            result => result?,
        };
        ensure!(
            metadata.is_file() && metadata.len() <= SIDECAR_LIMIT,
            "Invalid lyrics sidecar {}",
            old.display()
        );
        let content = fs::read(&old)?;
        if let Ok(existing) = fs::symlink_metadata(&new) {
            if keep_existing {
                continue;
            }
            ensure!(
                existing.is_file()
                    && existing.len() == metadata.len()
                    && fs::read(&new)? == content,
                "Lyrics destination conflicts with {}",
                new.display()
            );
        } else {
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            temp.write_all(&content)?;
            temp.persist_noclobber(&new)?;
        }
        copied.push(old);
    }
    Ok(copied)
}

fn clean_lyrics(source: &Path, old: Vec<PathBuf>) -> Result<()> {
    if old.is_empty() {
        return Ok(());
    }
    let directory = source.parent().context("Missing source folder")?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && audio_path(&entry.path())
            && entry.path().file_stem() == source.file_stem()
        {
            return Ok(());
        }
    }
    for path in old {
        fs::remove_file(path)?;
    }
    Ok(())
}

async fn apply(
    root: &Path,
    item: &TrackPlan,
    options: &Options,
    updates: Updates,
    store: &Store,
    run: &Run,
) -> Result<bool> {
    run.check_cancelled()?;
    let source = &item.song.path;
    let destination = &item.destination;
    let parent = destination.parent().context("Missing destination folder")?;
    item.song.verify()?;
    music_directory(root, parent)?;
    let mut changed = false;
    let folder_update = updates
        .cover
        .as_ref()
        .filter(|_| source.parent() == destination.parent())
        .zip(item.folder_cover.as_ref())
        .map(|(cover, (path, _))| (cover.clone(), path));

    if item.convert || updates.cover.is_some() {
        let (stage, output) = stage_file(parent, source, destination.extension())?;
        let format = options.format.filter(|_| item.convert);
        let bitrate = options.bitrate;
        let permissions = fs::metadata(source)?.permissions();
        if let Some(format) = format {
            tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return Err(Cancelled.into()),
                result = convert(source, &output, format, bitrate) => result?,
            }
        }
        let source_for_tags = source.clone();
        let tagged_output = output.clone();
        tokio::task::spawn_blocking(move || {
            if format.is_none() {
                std::io::copy(
                    &mut fs::File::open(&source_for_tags)?,
                    &mut fs::File::create(&tagged_output)?,
                )?;
            }
            write_tags(
                &tagged_output,
                &source_for_tags,
                format,
                bitrate,
                updates.cover,
            )?;
            let completed = fs::File::open(&tagged_output)?;
            completed.set_permissions(permissions)?;
            completed.sync_all()?;
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        // After publication starts, finish the associated sidecars and Watchlist update.
        run.check_cancelled()?;
        item.song.verify()?;
        let sidecars = copy_lyrics(source, destination, false)?;
        if source == destination {
            fs::rename(output, destination)?;
        } else {
            fs::hard_link(output, destination)
                .context("Publish new audio without overwriting existing files")?;
            if let Err(error) = fs::remove_file(source) {
                let _ = fs::remove_file(destination);
                return Err(error).context("Remove old audio file");
            }
        }
        drop(stage);
        changed = true;
        finish_move(source, destination, sidecars, store, run).await;
    } else if source != destination {
        let sidecars = copy_lyrics(source, destination, false)?;
        publish_move(source, destination)?;
        changed = true;
        finish_move(source, destination, sidecars, store, run).await;
    }
    if let Some((cover, path)) = folder_update
        && let Err(error) = upgrade_folder_cover(path, &cover).await
    {
        run.error(Some(path), error.context("Update album cover file"));
    }
    if let Some(lyrics) = updates.lyrics {
        if let Err(error) = save_lyrics(destination, &lyrics) {
            run.error(Some(destination), error.context("Write lyrics"));
            run.update(|status| status.unresolved += 1);
        } else {
            changed = true;
        }
    }
    Ok(changed)
}

async fn finish_move(
    source: &Path,
    destination: &Path,
    sidecars: Vec<PathBuf>,
    store: &Store,
    run: &Run,
) {
    if source != destination
        && let Err(error) = store.relocate(source, destination).await
    {
        run.error(
            Some(destination),
            error.context("Update Watchlist location"),
        );
    }
    if let Err(error) = clean_lyrics(source, sidecars) {
        run.error(Some(source), error.context("Clean up moved lyrics"));
    }
}

pub(super) struct QuarantinedSong {
    keeper: PathBuf,
    keeper_stamp: Stamp,
    files: Vec<(PathBuf, Stamp)>,
}

#[derive(Serialize)]
pub struct QuarantinePreview {
    pub keep: String,
    pub delete: Vec<String>,
}

impl QuarantinedSong {
    pub fn preview(&self, root: &Path) -> QuarantinePreview {
        let relative = |path: &Path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string()
        };
        QuarantinePreview {
            keep: relative(&self.keeper),
            // The audio file is displayed first and deleted last.
            delete: self
                .files
                .iter()
                .rev()
                .map(|(path, _)| relative(path))
                .collect(),
        }
    }

    pub fn delete(&mut self, root: &Path) -> Result<()> {
        let folder = root.join(DUPLICATES);
        ensure!(
            self.keeper.starts_with(root) && !self.keeper.starts_with(&folder),
            "The kept song is outside the active library"
        );
        verify_stamp(&self.keeper, &self.keeper_stamp)
            .context("The kept song has changed or is missing")?;
        for (path, stamp) in &self.files {
            ensure!(path.starts_with(&folder), "Invalid quarantine path");
            verify_stamp(path, stamp).with_context(|| {
                format!("Quarantined file changed or is missing: {}", path.display())
            })?;
        }
        let parent = self
            .files
            .first()
            .and_then(|(path, _)| path.parent())
            .map(Path::to_path_buf);
        while let Some((path, _)) = self.files.first() {
            fs::remove_file(path).with_context(|| format!("Delete {}", path.display()))?;
            self.files.remove(0);
        }
        if let Some(parent) = parent {
            for directory in parent.ancestors().take_while(|path| *path != folder) {
                if fs::remove_dir(directory).is_err() {
                    break;
                }
            }
        }
        Ok(())
    }
}

fn verify_stamp(path: &Path, stamp: &Stamp) -> Result<()> {
    let parent = path.parent().context("Missing file directory")?;
    ensure!(
        parent.canonicalize()? == parent && &Stamp::read(path)? == stamp,
        "File changed"
    );
    Ok(())
}

fn quarantine_orphaned_covers(
    source: &Path,
    destination: &Path,
    files: &mut Vec<(PathBuf, Stamp)>,
) -> Result<()> {
    ensure!(source.canonicalize()? == source, "Duplicate folder changed");
    let mut covers = Vec::new();
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        // Artwork may still belong to another song or a release in a subfolder.
        if kind.is_dir() || kind.is_symlink() || audio_path(&path) {
            return Ok(());
        }
        if kind.is_file() && folder_cover_path(&path) {
            covers.push((path, entry.file_name()));
        }
    }
    covers.sort_unstable();
    for (path, name) in covers {
        let stamp = Stamp::read(&path)?;
        verify_stamp(&path, &stamp)?;
        let quarantined = destination.join(name);
        publish_move(&path, &quarantined)?;
        let stamp = Stamp::read(&quarantined)?;
        // Keep the audio last so the review displays it first and removes it last.
        files.push((quarantined, stamp));
    }
    Ok(())
}

fn prune_duplicate_folders(root: &Path, folder: &Path) -> Result<()> {
    for directory in folder.ancestors().take_while(|path| *path != root) {
        ensure!(
            directory.starts_with(root) && directory.canonicalize()? == directory,
            "Duplicate folder changed"
        );
        match fs::remove_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

async fn quarantine(
    root: &Path,
    song: &Song,
    keeper: &Path,
    keeper_stamp: &Stamp,
    store: &Store,
    run: &Run,
) -> Result<QuarantinedSong> {
    song.verify()?;
    let source_folder = song.path.parent().context("Missing duplicate folder")?;
    let folder = root.join(DUPLICATES);
    music_directory(root, &folder)?;
    let staging = tempfile::Builder::new()
        .prefix("copy-")
        .tempdir_in(&folder)?;
    let destination = staging.path().join(song.path.strip_prefix(root)?);
    let parent = destination
        .parent()
        .context("Missing quarantine directory")?;
    music_directory(root, parent)?;
    let sidecars = copy_lyrics(&song.path, &destination, false)?;
    let mut files = sidecars
        .iter()
        .map(|source| {
            let path = parent.join(source.file_name().context("Missing lyrics file name")?);
            let stamp = Stamp::read(&path)?;
            Ok((path, stamp))
        })
        .collect::<Result<Vec<_>>>()?;
    publish_move(&song.path, &destination)?;
    let _ = staging.keep();
    let stamp = Stamp::read(&destination)?;
    if let Err(error) = copy_lyrics(&destination, keeper, true) {
        run.error(
            Some(keeper),
            error.context("Preserve duplicate lyrics beside the kept song"),
        );
    }
    finish_move(&song.path, keeper, sidecars, store, run).await;
    if source_folder != root {
        if let Err(error) = quarantine_orphaned_covers(source_folder, parent, &mut files) {
            run.error(
                Some(source_folder),
                error.context("Quarantine leftover covers"),
            );
        }
        if let Err(error) = prune_duplicate_folders(root, source_folder) {
            run.error(
                Some(source_folder),
                error.context("Remove empty duplicate folders"),
            );
        }
    }
    files.push((destination, stamp));
    Ok(QuarantinedSong {
        keeper: keeper.to_owned(),
        keeper_stamp: keeper_stamp.clone(),
        files,
    })
}

pub(super) async fn optimize(
    root: &Path,
    plan: &Plan,
    run: &Run,
    catalog: &mut Catalog,
    store: &Store,
) {
    let duplicate_origins: HashSet<_> = plan
        .tracks
        .iter()
        .filter_map(|item| item.duplicate_of.as_ref())
        .collect();
    let mut keepers = HashMap::new();
    let mut cache = CoverCache::new();
    for item in plan
        .tracks
        .iter()
        .filter(|item| !item.conflict && item.duplicate_of.is_none())
    {
        if run.cancel.is_cancelled() {
            return;
        }
        if !item.needs_work() {
            if duplicate_origins.contains(&item.song.path)
                && item.song.verify().is_ok()
                && let Ok(stamp) = super::plan::Stamp::read(&item.song.path)
            {
                keepers.insert(&item.song.path, (&item.song.path, stamp));
            }
            continue;
        }
        let (result, unresolved, cover_retry, lyrics_retry) = match item.song.verify() {
            Ok(()) => {
                let updates = tokio::select! {
                    biased;
                    _ = run.cancel.cancelled() => return,
                    updates = refine(item, catalog, &mut cache, store, run) => updates,
                };
                let unresolved = updates.unresolved;
                let cover_retry = updates.cover_retry;
                let lyrics_retry = updates.lyrics_retry;
                (
                    apply(root, item, &plan.options, updates, store, run).await,
                    unresolved,
                    cover_retry,
                    lyrics_retry,
                )
            }
            Err(error) => (Err(error), false, None, None),
        };
        match result {
            Ok(changed) => {
                let needs_stamp = duplicate_origins.contains(&item.song.path)
                    || cover_retry.is_some()
                    || lyrics_retry.is_some();
                if needs_stamp && let Ok(stamp) = Stamp::read(&item.destination) {
                    if cover_retry.is_some() || lyrics_retry.is_some() {
                        match serde_json::to_vec(&stamp) {
                            Ok(key) => {
                                if let Err(error) = store
                                    .record_doctor_sidecar_retry(
                                        &item.destination,
                                        key,
                                        cover_retry,
                                        lyrics_retry,
                                    )
                                    .await
                                {
                                    run.error(
                                        Some(&item.destination),
                                        error.context("Save sidecar retry"),
                                    );
                                }
                            }
                            Err(error) => run.error(Some(&item.destination), error.into()),
                        }
                    }
                    if duplicate_origins.contains(&item.song.path) {
                        keepers.insert(&item.song.path, (&item.destination, stamp));
                    }
                }
                run.update(|status| {
                    status.changed += usize::from(changed);
                    status.unresolved += usize::from(unresolved);
                });
            }
            Err(error) if error.is::<Cancelled>() => return,
            Err(error) => run.error(Some(&item.song.path), error),
        }
        run.update(|status| status.processed += 1);
    }

    for item in plan
        .tracks
        .iter()
        .filter(|item| item.duplicate_of.is_some())
    {
        if run.cancel.is_cancelled() {
            return;
        }
        let keeper = item
            .duplicate_of
            .as_ref()
            .and_then(|path| keepers.get(path));
        let result = match keeper {
            Some((path, stamp)) => match verify_stamp(path, stamp) {
                Ok(()) => quarantine(root, &item.song, path, stamp, store, run).await,
                Err(error) => Err(error.context("The copy to keep changed after analysis")),
            },
            None => Err(anyhow::anyhow!("The copy to keep could not be verified")),
        };
        match result {
            Ok(song) => {
                run.quarantine.lock().expect("Doctor quarantine").push(song);
                run.update(|status| {
                    status.changed += 1;
                    status.quarantined += 1;
                });
            }

            Err(error) => run.error(Some(&item.song.path), error),
        }
        run.update(|status| status.processed += 1);
    }
}

#[cfg(test)]
mod tests;
