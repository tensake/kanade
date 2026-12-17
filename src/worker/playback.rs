use std::{
    collections::VecDeque,
    ffi::OsString,
    fs::{File, Metadata},
    io::{self, BufReader, Read},
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use lofty::{config::ParseOptions, file::TaggedFileExt, picture::PictureType, probe::Probe};
use tempfile::NamedTempFile;
use tokio::{
    process::Command,
    sync::{Mutex, OnceCell, Semaphore},
};

const CACHE_FILES: usize = 8;
const MAX_COMPAT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ARTWORK_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct Playback {
    root: PathBuf,
    cache: Arc<Mutex<VecDeque<(FileKey, CacheEntry)>>>,
    encoders: Arc<Semaphore>,
    artwork_slots: Arc<Semaphore>,
}

type CacheEntry = Arc<OnceCell<NamedTempFile>>;

#[derive(PartialEq, Eq)]
struct FileKey {
    path: PathBuf,
    length: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl FileKey {
    fn new(path: PathBuf, metadata: &Metadata) -> Self {
        Self {
            path,
            length: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        }
    }
}

pub fn mime(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "m4a" | "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "aif" | "aiff" => "audio/aiff",
        "wma" => "audio/x-ms-wma",
        _ => return None,
    })
}

fn is_library_path(path: &Path) -> bool {
    mime(path).is_some()
        && path.components().all(|component| {
            matches!(component, Component::Normal(name)
            if !name.as_encoded_bytes().starts_with(b".kanade-"))
        })
}

pub fn audio_url(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    if !is_library_path(relative) {
        return None;
    }
    Some(format!(
        "/library/audio/{}",
        URL_SAFE_NO_PAD.encode(relative.as_os_str().as_encoded_bytes())
    ))
}

pub fn artwork_url(audio: &str) -> Option<String> {
    audio
        .strip_prefix("/library/audio/")
        .map(|token| format!("/library/artwork/{token}"))
}

pub(crate) fn decode_path(token: &str) -> Option<PathBuf> {
    if token.len() > 8192 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(bytes))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(OsString::from(String::from_utf8(bytes).ok()?));
    is_library_path(&path).then_some(path)
}

#[cfg(unix)]
fn open_audio(root: &Path, relative: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};

    let directories = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = open(root, directories, Mode::empty())?;
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            directory = openat(
                &directory,
                component.as_os_str(),
                directories,
                Mode::empty(),
            )?;
        }
    }
    let name = relative.file_name().ok_or(io::ErrorKind::NotFound)?;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    Ok(openat(&directory, name, flags, Mode::empty())?.into())
}

#[cfg(not(unix))]
fn open_audio(root: &Path, relative: &Path) -> io::Result<File> {
    let path = root.join(relative);
    if path.canonicalize()? != path {
        return Err(io::ErrorKind::NotFound.into());
    }
    File::open(path)
}

pub struct AudioFile {
    pub file: File,
    pub mime: &'static str,
}

pub struct Artwork {
    pub data: Vec<u8>,
    pub mime: &'static str,
}

impl Artwork {
    fn from_bytes(data: &[u8]) -> Option<Self> {
        Some(Self {
            mime: Self::image_mime(data)?,
            data: data.to_vec(),
        })
    }

    fn from_owned_bytes(data: Vec<u8>) -> Option<Self> {
        Some(Self {
            mime: Self::image_mime(&data)?,
            data,
        })
    }

    fn image_mime(data: &[u8]) -> Option<&'static str> {
        if data.len() as u64 > MAX_ARTWORK_BYTES {
            return None;
        }
        let mime = if data.starts_with(b"\xff\xd8\xff") {
            "image/jpeg"
        } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
            "image/gif"
        } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
            "image/webp"
        } else {
            return None;
        };
        Some(mime)
    }
}

impl Playback {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            cache: Arc::new(Mutex::new(VecDeque::new())),
            encoders: Arc::new(Semaphore::new(2)),
            artwork_slots: Arc::new(Semaphore::new(4)),
        }
    }

    pub async fn artwork(&self, token: &str) -> Result<Option<Artwork>> {
        let Some(path) = decode_path(token) else {
            return Ok(None);
        };
        let root = self.root.clone();
        let slot = self.artwork_slots.clone().acquire_owned().await?;
        Ok(tokio::task::spawn_blocking(move || {
            let _slot = slot;
            read_artwork(&root, &path)
        })
        .await?)
    }

    pub async fn open(&self, token: &str, compatible: bool) -> Result<Option<AudioFile>> {
        let Some(path) = decode_path(token) else {
            return Ok(None);
        };
        let root = self.root.clone();
        let Some((path, file, metadata)) = tokio::task::spawn_blocking(move || {
            let file = open_audio(&root, &path).ok()?;
            let metadata = file.metadata().ok()?;
            metadata.is_file().then_some((path, file, metadata))
        })
        .await?
        else {
            return Ok(None);
        };
        if !compatible {
            return Ok(mime(&path).map(|mime| AudioFile { file, mime }));
        }
        let key = FileKey::new(path, &metadata);
        let entry = {
            let mut cache = self.cache.lock().await;
            let entry = cache
                .iter()
                .position(|(existing, _)| *existing == key)
                .and_then(|index| cache.remove(index))
                .map(|(_, entry)| entry)
                .unwrap_or_default();
            cache.push_front((key, entry.clone()));
            cache.truncate(CACHE_FILES);
            entry
        };
        let converted = entry
            .get_or_try_init(|| async {
                let _slot = self.encoders.acquire().await?;
                convert(file).await
            })
            .await?;
        Ok(Some(AudioFile {
            file: converted.reopen()?,
            mime: "audio/mpeg",
        }))
    }
}

fn read_artwork(root: &Path, path: &Path) -> Option<Artwork> {
    let audio = open_audio(root, path).ok()?;
    if !audio.metadata().ok()?.is_file() {
        return None;
    }
    // Album sidecars are common and cheap to serve. Tags also cover flat or imported libraries.
    let sibling = path.parent()?;
    for name in [
        "cover.jpg",
        "cover.png",
        "cover.jpeg",
        "cover.webp",
        "folder.jpg",
        "folder.png",
        "front.jpg",
    ] {
        if let Ok(file) = open_audio(root, &sibling.join(name))
            && file
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_ARTWORK_BYTES)
        {
            let mut bytes = Vec::new();
            if file
                .take(MAX_ARTWORK_BYTES + 1)
                .read_to_end(&mut bytes)
                .is_ok()
                && let Some(artwork) = Artwork::from_owned_bytes(bytes)
            {
                return Some(artwork);
            }
        }
    }
    let options = ParseOptions::new().read_properties(false);
    let tagged = Probe::new(BufReader::new(audio))
        .options(options)
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    [PictureType::CoverFront, PictureType::Other]
        .into_iter()
        .find_map(|kind| {
            tagged
                .tags()
                .iter()
                .flat_map(|tag| tag.pictures())
                .filter(|picture| picture.pic_type() == kind)
                .find_map(|picture| Artwork::from_bytes(picture.data()))
        })
}

async fn convert(source: File) -> Result<NamedTempFile> {
    let output = NamedTempFile::new().context("Stage compatible audio")?;
    #[cfg(unix)]
    let (input, destination) = ("/dev/stdin", "/dev/stdout");
    #[cfg(not(unix))]
    let (input, destination) = ("pipe:0", "pipe:1");
    // The source is already open inside the library. FFmpeg never receives a request path.
    let status = tokio::time::timeout(
        Duration::from_secs(90),
        Command::new("ffmpeg")
            .kill_on_drop(true)
            .stdin(Stdio::from(source))
            .stdout(Stdio::from(output.reopen()?))
            .stderr(Stdio::null())
            .args([
                "-v",
                "error",
                "-nostdin",
                "-y",
                "-protocol_whitelist",
                "file,pipe",
                "-format_whitelist",
                "mp3,flac,mov,mp4,m4a,3gp,3g2,mj2,aac,ogg,wav,aiff,asf",
                "-i",
                input,
                "-map",
                "0:a:0",
                "-map_metadata",
                "-1",
                "-vn",
                "-ac",
                "2",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "192k",
                "-fs",
            ])
            .arg(MAX_COMPAT_BYTES.to_string())
            .args(["-f", "mp3", destination])
            .status(),
    )
    .await
    .context("Compatible audio encoding timed out")??;
    let size = output.as_file().metadata()?.len();
    ensure!(
        status.success() && size > 0 && size < MAX_COMPAT_BYTES,
        "Cannot encode compatible audio"
    );
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_the_owned_sidecar_buffer_with_the_same_mime() {
        let signatures: &[(&[u8], &str)] = &[
            (b"\xff\xd8\xff", "image/jpeg"),
            (b"\x89PNG\r\n\x1a\n", "image/png"),
            (b"GIF87a", "image/gif"),
            (b"GIF89a", "image/gif"),
            (b"RIFF\0\0\0\0WEBP", "image/webp"),
        ];
        for &(signature, mime) in signatures {
            let bytes = signature.to_vec();
            let address = bytes.as_ptr();
            let borrowed = Artwork::from_bytes(&bytes).unwrap();
            let owned = Artwork::from_owned_bytes(bytes).unwrap();
            assert_eq!(owned.data.as_ptr(), address);
            assert_eq!(owned.data, borrowed.data);
            assert_eq!((owned.mime, borrowed.mime), (mime, mime));
        }
    }

    #[test]
    fn retains_the_sidecar_size_and_format_checks() {
        assert!(Artwork::from_owned_bytes(b"not an image".to_vec()).is_none());
        let mut bytes = vec![0; MAX_ARTWORK_BYTES as usize];
        bytes[..3].copy_from_slice(b"\xff\xd8\xff");
        let mut artwork = Artwork::from_owned_bytes(bytes).unwrap();
        artwork.data.push(0);
        assert!(Artwork::from_bytes(&artwork.data).is_none());
        assert!(Artwork::from_owned_bytes(artwork.data).is_none());
    }

    #[tokio::test]
    async fn opens_only_audio_files_in_the_active_library() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("music");
        let folder = root.join("album");
        std::fs::create_dir_all(&folder)?;
        let song = folder.join("例 OPUS.opus");
        std::fs::write(&song, b"audio")?;
        let outside = temp.path().join("outside.opus");
        std::fs::write(&outside, b"other audio")?;
        let playback = Playback::new(root.clone());
        let url = audio_url(&root, &song).context("library track URL")?;
        let token = url.rsplit('/').next().unwrap();
        let audio = playback.open(token, false).await?.context("song source")?;
        assert_eq!(audio.mime, "audio/ogg");
        assert_eq!(audio.file.metadata()?.len(), 5);

        assert!(audio_url(&root, &outside).is_none());
        for rejected in [
            "../outside.opus",
            ".kanade-doctor-duplicates/song.opus",
            "album/cover.png",
        ] {
            assert!(
                playback
                    .open(&URL_SAFE_NO_PAD.encode(rejected), false)
                    .await?
                    .is_none()
            );
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, folder.join("link.opus"))?;
            std::os::unix::fs::symlink(temp.path(), root.join("linked"))?;
            for rejected in ["album/link.opus", "linked/outside.opus"] {
                assert!(
                    playback
                        .open(&URL_SAFE_NO_PAD.encode(rejected), false)
                        .await?
                        .is_none()
                );
            }
        }
        Ok(())
    }
}
