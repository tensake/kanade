use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail};
use lofty::{
    config::{ParseOptions, WriteOptions},
    file::TaggedFileExt,
    probe::Probe,
    tag::{Accessor, ItemKey, Tag, TagExt},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::Command,
    time::timeout,
};
use walkdir::WalkDir;

use crate::{
    catalog::{Album, Credit, Track},
    cookies::YouTubeCookies,
    settings::{AudioFormat, DownloadSettings, render_layout},
};

const AUDIO: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "ogg", "oga", "opus", "wav", "aif", "aiff", "mp4", "wma",
];
pub(super) fn audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| AUDIO.iter().any(|kind| ext.eq_ignore_ascii_case(kind)))
}

pub(crate) fn append_extension(stem: &Path, extension: &str) -> PathBuf {
    let mut path = stem.as_os_str().to_owned();
    path.push(".");
    path.push(extension);
    path.into()
}

pub(super) fn audio_at_stem(stem: &Path) -> Option<PathBuf> {
    let parent = stem.parent()?;
    if parent.canonicalize().ok().as_deref() != Some(parent) {
        return None;
    }
    AUDIO
        .iter()
        .map(|ext| append_extension(stem, ext))
        .find(|path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()))
}

pub(super) fn library_entries(
    root: &Path,
) -> walkdir::FilterEntry<walkdir::IntoIter, impl FnMut(&walkdir::DirEntry) -> bool> {
    WalkDir::new(root).into_iter().filter_entry(|entry| {
        entry.depth() == 0
            || !(entry.file_type().is_dir()
                && entry.file_name().to_string_lossy().starts_with(".kanade-"))
    })
}

pub(super) fn music_directory(root: &Path, dir: &Path) -> Result<()> {
    let mut current = root.to_owned();
    for part in dir.strip_prefix(root)?.components() {
        current.push(part);
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        if !fs::symlink_metadata(&current)?.is_dir() {
            bail!("Invalid or symlinked music directory {}", current.display());
        }
    }
    Ok(())
}

type Key = (String, String, String);

pub(super) fn normalize(value: &str) -> String {
    value
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn key(artist: &str, album: &str, title: &str) -> Key {
    (normalize(artist), normalize(album), normalize(title))
}

fn tags(path: &Path) -> Result<HashSet<Key>> {
    let mut options = ParseOptions::new();
    options.read_properties(false);
    options.read_cover_art(false);
    let file = Probe::open(path)?.options(options).read()?;
    let mut keys = HashSet::new();
    for tag in file.tags() {
        if let (Some(album), Some(title)) = (tag.album(), tag.title()) {
            for artist in tag
                .get_strings(ItemKey::TrackArtist)
                .chain(tag.get_strings(ItemKey::AlbumArtist))
            {
                keys.insert(key(artist, &album, &title));
            }
        }
    }
    Ok(keys)
}

#[derive(Default)]
pub struct LibraryIndex {
    files: HashMap<PathBuf, CachedTags>,
    locations: HashMap<Key, PathBuf>,
    ambiguous: HashSet<Key>,
    stems: HashMap<PathBuf, PathBuf>,
}

struct CachedTags {
    modified: SystemTime,
    size: u64,
    identities: HashSet<Key>,
}

impl LibraryIndex {
    pub async fn refresh(self, root: PathBuf) -> Result<Self> {
        tokio::task::spawn_blocking(move || self.read(root)).await?
    }

    fn read(mut self, root: PathBuf) -> Result<Self> {
        self.locations.clear();
        self.ambiguous.clear();
        self.stems.clear();
        let mut files = HashMap::new();
        for entry in library_entries(&root) {
            let entry = entry.context("Walk the music library")?;
            let path = entry.path();
            if !entry.file_type().is_file() || !audio_path(path) {
                continue;
            }
            self.stems
                .entry(path.with_extension(""))
                .or_insert_with(|| path.to_owned());
            let metadata = entry.metadata()?;
            let modified = metadata.modified()?;
            let size = metadata.len();
            if let Some(cached) = self.files.remove(path)
                && cached.modified == modified
                && cached.size == size
            {
                self.record_locations(path, cached.identities.iter().cloned());
                files.insert(path.to_owned(), cached);
                continue;
            }
            if let Ok(identities) = tags(path) {
                self.record_locations(path, identities.iter().cloned());
                files.insert(
                    path.to_owned(),
                    CachedTags {
                        modified,
                        size,
                        identities,
                    },
                );
            }
        }
        self.files = files;
        Ok(self)
    }

    pub fn exists(&self, stem: &Path, album: &Album, track: &Track, artists: &[Credit]) -> bool {
        self.stems.contains_key(stem)
            || artists.iter().chain(&album.artists).any(|credit| {
                self.locations
                    .contains_key(&key(&credit.name, &album.title, &track.title))
            })
    }

    pub fn add(&mut self, dest: &Path, album: &Album, track: &Track, artists: &[Credit]) {
        self.stems.insert(dest.with_extension(""), dest.to_owned());
        self.record_locations(
            dest,
            artists
                .iter()
                .chain(&album.artists)
                .map(|credit| key(&credit.name, &album.title, &track.title)),
        );
    }

    fn record_locations(&mut self, path: &Path, identities: impl IntoIterator<Item = Key>) {
        for identity in identities {
            if let Some(existing) = self.locations.get(&identity) {
                if existing != path {
                    self.ambiguous.insert(identity);
                }
            } else {
                self.locations.insert(identity, path.to_owned());
            }
        }
    }

    pub fn existing_file(
        &self,
        stem: &Path,
        album: &Album,
        track: &Track,
        artists: &[Credit],
    ) -> Option<&Path> {
        self.matched_file(album, track, artists)
            .or_else(|| self.stems.get(stem).map(PathBuf::as_path))
            .or_else(|| {
                artists.iter().chain(&album.artists).find_map(|credit| {
                    self.locations
                        .get(&key(&credit.name, &album.title, &track.title))
                        .map(PathBuf::as_path)
                })
            })
    }

    pub fn matched_file(&self, album: &Album, track: &Track, artists: &[Credit]) -> Option<&Path> {
        let mut path = None;
        for credit in artists.iter().chain(&album.artists) {
            let identity = key(&credit.name, &album.title, &track.title);
            if let Some(location) = self.locations.get(&identity).map(PathBuf::as_path) {
                if self.ambiguous.contains(&identity) || path.is_some_and(|path| path != location) {
                    return None;
                }
                path = Some(location);
            }
        }
        path
    }

    pub fn sidecar_file(
        &self,
        stem: &Path,
        album: &Album,
        track: &Track,
        artists: &[Credit],
    ) -> Option<&Path> {
        self.matched_file(album, track, artists).or_else(|| {
            let path = self.stems.get(stem)?;
            self.files
                .get(path)
                .is_none_or(|cached| cached.identities.is_empty())
                .then_some(path.as_path())
        })
    }
}

#[derive(Clone)]
pub struct Library {
    pub root: PathBuf,
    pub(super) settings: DownloadSettings,
    youtube_cookies: Option<YouTubeCookies>,
    pub(super) installs: std::sync::Arc<tokio::sync::Mutex<()>>,
}

fn folder_artist<'a>(album: &'a Album, artists: &'a [Credit]) -> Option<&'a str> {
    let album_artist = album.artists.first().map(|credit| credit.name.as_str());
    match album_artist {
        Some(artist) if !artist.eq_ignore_ascii_case("Various Artists") => Some(artist),
        _ => artists
            .iter()
            .chain(&album.artists)
            .find(|credit| !credit.name.eq_ignore_ascii_case("Various Artists"))
            .map(|credit| credit.name.as_str()),
    }
}

impl Library {
    pub fn new(root: PathBuf, settings: DownloadSettings) -> Result<Self> {
        fs::create_dir_all(&root)?;
        let root = root.canonicalize().context("Open the music directory")?;
        Ok(Self {
            root,
            settings,
            youtube_cookies: None,
            installs: Default::default(),
        })
    }

    pub fn with_youtube_cookies(mut self, cookies: YouTubeCookies) -> Self {
        self.youtube_cookies = Some(cookies);
        self
    }

    pub fn configure(&mut self, settings: DownloadSettings) {
        self.settings = settings;
    }

    pub fn destination_stem(
        &self,
        album: &Album,
        track: &Track,
        artists: &[Credit],
        number: u32,
    ) -> Result<PathBuf> {
        let artist =
            folder_artist(album, artists).context("YouTube Music album has no primary artist")?;
        Ok(self.root.join(render_layout(
            &self.settings.layout,
            artist,
            &album.title,
            &track.title,
            number,
        )?))
    }

    async fn fetch_audio(
        &self,
        url: &str,
        directory: &Path,
        cookies: Option<&Path>,
        progress: &(dyn Fn(f64) + Sync),
    ) -> Result<std::process::Output> {
        let (selector, audio_format) = downloader_formats(self.settings.format);
        let mut command = Command::new("yt-dlp");
        if let Some(cookies) = cookies {
            command.arg("--cookies").arg(cookies);
        }
        command
            .args([
                "--ignore-config",
                "--js-runtimes",
                "node",
                "--no-playlist",
                "--progress",
                "--newline",
                "--color",
                "never",
                "--progress-delta",
                "0.25",
                "--progress-template",
                "download:kanade:%(progress._percent_str)s",
                "--quiet",
                "--socket-timeout",
                "30",
            ])
            .args(["-f", &selector, "-x", "--audio-format", audio_format, "-o"])
            .arg(directory.join("track.%(ext)s"))
            .arg("--")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().context("Run yt-dlp")?;
        #[cfg(unix)]
        let mut group = DownloadProcessGroup(
            child
                .id()
                .and_then(|id| rustix::process::Pid::from_raw(id as i32)),
        );
        let stdout = child.stdout.take().expect("piped yt-dlp stdout");
        let stderr = child.stderr.take().expect("piped yt-dlp stderr");
        let (status, _, stderr) = timeout(Duration::from_secs(900), async {
            tokio::try_join!(
                child.wait(),
                read_download_output(stdout, progress, false),
                read_download_output(stderr, progress, true)
            )
        })
        .await
        .context("YouTube download timed out")?
        .context("Read yt-dlp result")?;
        #[cfg(unix)]
        {
            group.0 = None;
        }
        Ok(std::process::Output {
            status,
            stdout: Vec::new(),
            stderr: stderr.into_bytes(),
        })
    }

    pub async fn install(
        &self,
        stem: &Path,
        album: &Album,
        track: &Track,
        artists: &[Credit],
        number: u32,
        progress: &(dyn Fn(f64) + Sync),
    ) -> Result<(PathBuf, bool)> {
        let soundcloud = track
            .soundcloud
            .as_deref()
            .and_then(crate::catalog::secondary::Link::soundcloud_track);
        let url = soundcloud
            .clone()
            .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={}", track.video));
        let parent = stem.parent().context("Missing music destination")?;
        music_directory(&self.root, parent)?;
        let temp = tempfile::Builder::new()
            .prefix(".kanade-")
            .tempdir_in(parent)?;
        let output = self.fetch_audio(&url, temp.path(), None, progress).await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr
                .lines()
                .find(|line| line.starts_with("ERROR:"))
                .unwrap_or("yt-dlp failed");
            if soundcloud.is_some()
                || !detail
                    .to_ascii_lowercase()
                    .contains("sign in to confirm your age")
            {
                bail!("{detail}");
            }
            let cookies = match &self.youtube_cookies {
                Some(cookies) => cookies.snapshot().await?,
                None => None,
            };
            let Some(cookies) = cookies else {
                bail!(
                    "YouTube requires age verification. Import cookies in Settings → Downloads, then retry."
                );
            };
            let authenticated = self
                .fetch_audio(&url, temp.path(), Some(cookies.path()), progress)
                .await?;
            if !authenticated.status.success() {
                bail!(
                    "YouTube download failed with the imported cookies. Check that the track plays in your browser while signed in, then export fresh cookies and retry."
                );
            }
        }

        publish_audio(temp.path(), stem, album, track, artists, number)
    }
}

fn downloader_formats(format: AudioFormat) -> (String, &'static str) {
    // yt-dlp can package these codecs as audio without re-encoding the stream.
    const COPYABLE_AUDIO: &str = "[acodec~='^(opus|vorbis|mp4a|aac|flac|mp3)']";
    let original = format == AudioFormat::Original;
    let selector = if original {
        format!("bestaudio{COPYABLE_AUDIO}/best{COPYABLE_AUDIO}")
    } else {
        "bestaudio/best".into()
    };
    let audio_format = if original { "best" } else { format.extension() };
    (selector, audio_format)
}

fn publish_audio(
    directory: &Path,
    stem: &Path,
    album: &Album,
    track: &Track,
    artists: &[Credit],
    number: u32,
) -> Result<(PathBuf, bool)> {
    let mut audio = fs::read_dir(directory)?.filter_map(|entry| {
        let path = entry.ok()?.path();
        (path.file_stem()? == "track" && audio_path(&path)).then_some(path)
    });
    let downloaded = audio
        .next()
        .context("yt-dlp did not produce an audio file")?;
    anyhow::ensure!(
        audio.next().is_none(),
        "yt-dlp produced multiple audio files"
    );
    let extension = downloaded
        .extension()
        .and_then(|ext| ext.to_str())
        .context("Missing audio extension")?;
    let destination = append_extension(stem, extension);
    let file_type = Probe::open(&downloaded)?
        .file_type()
        .context("Unsupported audio format")?;
    let mut tags = Tag::new(file_type.primary_tag_type());
    tags.set_artist(
        artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    );
    tags.insert_text(
        ItemKey::AlbumArtist,
        folder_artist(album, artists)
            .context("YouTube Music album has no primary artist")?
            .to_owned(),
    );
    tags.set_album(album.title.clone());
    tags.set_title(track.title.clone());
    tags.set_track(number);
    tags.save_to_path(&downloaded, WriteOptions::default())
        .context("Write audio tags")?;
    match fs::hard_link(downloaded, &destination) {
        Ok(()) => Ok((destination, true)),
        Err(error)
            if error.kind() == ErrorKind::AlreadyExists
                && fs::symlink_metadata(&destination).is_ok_and(|metadata| metadata.is_file()) =>
        {
            Ok((destination, false))
        }
        Err(error) => Err(error).context("Publish the tagged music file"),
    }
}

async fn read_download_output(
    stream: impl AsyncRead + Unpin,
    progress: &(dyn Fn(f64) + Sync),
    keep_errors: bool,
) -> std::io::Result<String> {
    let mut stream = BufReader::new(stream);
    let mut buffer = Vec::new();
    let mut errors = String::new();
    while stream.read_until(b'\n', &mut buffer).await? != 0 {
        let line = String::from_utf8_lossy(&buffer);
        if let Some(percent) = line
            .trim()
            .strip_prefix("kanade:")
            .and_then(|line| line.strip_suffix('%'))
            && let Ok(value) = percent.trim().parse::<f64>()
            && value.is_finite()
        {
            // Leave headroom while yt-dlp extracts audio and kanade saves metadata.
            progress((value / 100.0).clamp(0.0, 0.97));
        } else if keep_errors && line.starts_with("ERROR:") && errors.is_empty() {
            errors.extend(line.chars().take(4096));
        }
        buffer.clear();
    }
    Ok(errors)
}

#[cfg(unix)]
struct DownloadProcessGroup(Option<rustix::process::Pid>);

#[cfg(unix)]
impl Drop for DownloadProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compilation_uses_first_named_track_artist() {
        let artist = |name: &str| Credit {
            name: name.into(),
            id: None,
        };
        let album = Album {
            release: Default::default(),
            title: "Compilation".into(),
            cover: None,
            thumbnail: None,
            artists: vec![artist("Various Artists")],
            tracks: vec![],
        };
        assert_eq!(
            folder_artist(&album, &[artist("First"), artist("Second")]),
            Some("First")
        );
        assert_eq!(folder_artist(&album, &[]), None);
    }

    #[test]
    fn layout_preserves_literal_title_and_cannot_escape() -> Result<()> {
        assert_eq!(
            render_layout(
                "{artist}/{album}/{track} - {song}",
                "A",
                "../B",
                "C/{artist}",
                1
            )?,
            PathBuf::from("A/_B/01 - C_{artist}"),
        );
        assert!(render_layout("../{song}", "A", "B", "C", 1).is_err());
        Ok(())
    }
}

#[cfg(test)]
mod download_tests {
    use super::*;

    #[test]
    fn original_only_requests_formats_supported_without_reencoding() {
        let (selector, format) = downloader_formats(AudioFormat::Original);
        assert_eq!(format, "best");
        assert_eq!(
            selector,
            "bestaudio[acodec~='^(opus|vorbis|mp4a|aac|flac|mp3)']/best[acodec~='^(opus|vorbis|mp4a|aac|flac|mp3)']"
        );
        for conversion in AudioFormat::CONVERSIONS {
            let (selector, format) = downloader_formats(conversion);
            assert_eq!(selector, "bestaudio/best");
            assert_eq!(format, conversion.extension());
        }
    }

    #[test]
    fn publishes_m4a_and_opus_with_tags_and_original_audio_packets() -> Result<()> {
        fn packet_hashes(path: &Path) -> Result<Vec<u8>> {
            let data = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a:0",
                    "-show_entries",
                    "packet=data_hash",
                    "-show_data_hash",
                    "sha256",
                    "-of",
                    "csv=p=0",
                ])
                .arg(path)
                .output()?;
            anyhow::ensure!(
                data.status.success() && !data.stdout.is_empty(),
                "Cannot hash audio packets in the fixture"
            );
            Ok(data.stdout)
        }
        let dir = tempfile::tempdir()?;
        let library = Library::new(
            dir.path().join("music"),
            DownloadSettings::new("original", "{song}".into())?,
        )?;
        for (ext, codec) in [("m4a", "aac"), ("opus", "libopus")] {
            let staging = tempfile::tempdir_in(dir.path())?;
            let audio = staging.path().join(format!("track.{ext}"));
            let output = std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=0.3",
                    "-c:a",
                    codec,
                ])
                .arg(&audio)
                .output()?;
            anyhow::ensure!(
                output.status.success(),
                "Cannot generate synthetic audio: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let expected_packets = packet_hashes(&audio)?;
            let artists = vec![Credit {
                name: "Fixture Artist".into(),
                id: None,
            }];
            let track = Track {
                video: "abcdefghijk".into(),
                soundcloud: None,
                title: format!("Song.v2.{ext}"),
                artists: artists.clone(),
                available: true,
                duration: None,
            };
            let album = Album {
                release: Default::default(),
                title: "Album".into(),
                artists: artists.clone(),
                tracks: vec![track.clone()],
                cover: None,
                thumbnail: None,
            };
            let stem = library.destination_stem(&album, &track, &artists, 1)?;
            let (destination, installed) =
                publish_audio(staging.path(), &stem, &album, &track, &artists, 1)?;
            assert!(installed);
            assert_eq!(destination, append_extension(&stem, ext));
            assert_eq!(audio_at_stem(&stem), Some(destination.clone()));
            assert!(tags(&destination)?.contains(&key("Fixture Artist", "Album", &track.title)));
            assert_eq!(packet_hashes(&destination)?, expected_packets);
        }
        Ok(())
    }
}
