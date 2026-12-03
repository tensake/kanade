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
    tag::{Accessor, ItemKey, Tag, TagExt, TagType},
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

pub(super) fn library_entries(
    root: &Path,
) -> walkdir::FilterEntry<walkdir::IntoIter, impl FnMut(&walkdir::DirEntry) -> bool> {
    WalkDir::new(root).into_iter().filter_entry(|entry| {
        entry.depth() == 0
            || !(entry.file_type().is_dir()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".audio-audit-"))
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

    pub fn exists(&self, dest: &Path, album: &Album, track: &Track, artists: &[Credit]) -> bool {
        self.stems.contains_key(&dest.with_extension(""))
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
        dest: &Path,
        album: &Album,
        track: &Track,
        artists: &[Credit],
    ) -> Option<&Path> {
        self.matched_file(album, track, artists)
            .or_else(|| {
                self.stems
                    .get(&dest.with_extension(""))
                    .map(PathBuf::as_path)
            })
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
        dest: &Path,
        album: &Album,
        track: &Track,
        artists: &[Credit],
    ) -> Option<&Path> {
        self.matched_file(album, track, artists).or_else(|| {
            let path = self.stems.get(&dest.with_extension(""))?;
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

    pub fn destination(
        &self,
        album: &Album,
        track: &Track,
        artists: &[Credit],
        number: u32,
    ) -> Result<PathBuf> {
        let artist =
            folder_artist(album, artists).context("YouTube Music album has no primary artist")?;
        let mut destination = self.root.join(render_layout(
            &self.settings.layout,
            artist,
            &album.title,
            &track.title,
            number,
        )?);
        destination
            .as_mut_os_string()
            .push(format!(".{}", self.settings.format.extension()));
        Ok(destination)
    }

    async fn fetch_audio(
        &self,
        url: &str,
        directory: &Path,
        cookies: Option<&Path>,
        progress: &(dyn Fn(f64) + Sync),
    ) -> Result<std::process::Output> {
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
                "download:audio-audit:%(progress._percent_str)s",
                "--quiet",
                "--socket-timeout",
                "30",
                "-f",
                "bestaudio/best",
                "-x",
                "--audio-format",
                self.settings.format.extension(),
                "-o",
            ])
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
        dest: &Path,
        album: &Album,
        track: &Track,
        artists: &[Credit],
        number: u32,
        progress: &(dyn Fn(f64) + Sync),
    ) -> Result<bool> {
        let url = format!("https://www.youtube.com/watch?v={}", track.video);
        let parent = dest.parent().context("Missing music destination")?;
        music_directory(&self.root, parent)?;
        let temp = tempfile::Builder::new()
            .prefix(".audio-audit-")
            .tempdir_in(parent)?;
        let output = self.fetch_audio(&url, temp.path(), None, progress).await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr
                .lines()
                .find(|line| line.starts_with("ERROR:"))
                .unwrap_or("yt-dlp failed");
            if !detail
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

        let audio = temp
            .path()
            .join(format!("track.{}", self.settings.format.extension()));
        let mut tags = Tag::new(match self.settings.format {
            AudioFormat::Mp3 => TagType::Id3v2,
            AudioFormat::M4a => TagType::Mp4Ilst,
            AudioFormat::Flac | AudioFormat::Opus => TagType::VorbisComments,
        });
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
        tags.save_to_path(&audio, WriteOptions::default())
            .context("Write audio tags")?;
        match fs::hard_link(audio, dest) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error).context("Publish the tagged music file"),
        }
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
            .strip_prefix("audio-audit:")
            .and_then(|line| line.strip_suffix('%'))
            && let Ok(value) = percent.trim().parse::<f64>()
            && value.is_finite()
        {
            // Leave headroom while yt-dlp extracts audio and Librarian saves metadata.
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
