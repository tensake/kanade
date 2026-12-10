use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex as SyncMutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use md5::{Digest, Md5};
use reqwest::{Client, redirect};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};
use url::Url;

use crate::{
    store::Store,
    worker::{playback::decode_path, usage::LibraryUsage},
};

#[derive(Clone)]
pub(crate) struct Settings {
    pub url: String,
    pub username: String,
    pub password: String,
    pub path_prefix: String,
    pub report_playback: bool,
}

impl Settings {
    pub fn validate(&mut self) -> Result<()> {
        let mut url = Url::parse(self.url.trim()).context("Enter an HTTP or HTTPS server URL.")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!("Enter an HTTP or HTTPS server URL without credentials, a query, or a fragment.");
        }
        let mut path = url.path().trim_end_matches('/').to_owned();
        path.push('/');
        url.set_path(&path);
        self.url = url.into();
        self.username = self.username.trim().to_owned();
        self.path_prefix = self.path_prefix.trim().trim_end_matches('/').to_owned();
        if self.username.is_empty() || self.password.is_empty() {
            bail!("Enter the Navidrome username and password.");
        }
        Ok(())
    }

    fn relative_path(&self, remote: &str) -> Option<PathBuf> {
        let path = Path::new(remote);
        let path = if self.path_prefix.is_empty() {
            path
        } else {
            path.strip_prefix(&self.path_prefix).ok()?
        };
        if path.as_os_str().is_empty()
            || path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return None;
        }
        Some(path.to_owned())
    }
}

fn cover_url(id: &str) -> String {
    format!(
        "/discover/artwork?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("id", id)
            .finish()
    )
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(rename = "subsonic-response")]
    result: Payload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payload {
    status: String,
    error: Option<ApiError>,
    song: Option<RemoteSong>,
    playlist: Option<RemotePlaylist>,
    album: Option<RemoteAlbum>,
    playlists: Option<RemotePlaylists>,
    starred2: Option<Starred>,
    #[serde(default)]
    search_result3: SearchResult,
    #[serde(rename = "openSubsonicExtensions", default)]
    extensions: Vec<Extension>,
}

#[derive(Deserialize)]
struct RemotePlaylist {
    id: String,
    #[serde(default)]
    name: String,
    owner: Option<String>,
    comment: Option<String>,
    #[serde(default)]
    entry: Vec<RemoteSong>,
}
#[derive(Deserialize)]
struct RemoteAlbum {
    name: String,
    #[serde(default)]
    song: Vec<RemoteSong>,
}
pub(crate) struct Collection {
    pub name: String,
    pub songs: Vec<crate::recommendations::model::Song>,
}
#[derive(Deserialize)]
struct RemotePlaylists {
    #[serde(default)]
    playlist: Vec<RemotePlaylist>,
}
#[derive(Deserialize)]
struct Starred {
    #[serde(default)]
    artist: Vec<serde_json::Value>,
}

#[derive(Debug)]
struct Rejected(u32);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Navidrome rejected the request (Subsonic error {}).",
            self.0
        )
    }
}
impl std::error::Error for Rejected {}
#[derive(Deserialize)]
struct ApiError {
    code: u32,
}

#[derive(Default, Deserialize)]
struct SearchResult {
    #[serde(default)]
    song: Vec<RemoteSong>,
}

#[derive(Deserialize)]
struct Extension {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteSong {
    id: String,
    path: Option<String>,
    title: String,
    artist: Option<String>,
    album: Option<String>,
    album_id: Option<String>,
    display_artist: Option<String>,
    cover_art: Option<String>,
    duration: Option<u64>,
    play_count: Option<u32>,
    played: Option<String>,
    music_brainz_id: Option<String>,
    #[serde(default)]
    isrc: Vec<String>,
    genre: Option<String>,
    artist_id: Option<String>,
    #[serde(default)]
    artists: Vec<serde_json::Value>,
    user_rating: Option<u8>,
    starred: Option<String>,
    #[serde(skip)]
    edited: SyncMutex<Option<Annotations>>,
}

impl RemoteSong {
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    fn annotated_song(&self) -> SongAnnotations {
        SongAnnotations {
            id: self.id.clone(),
            annotations: self.annotations(),
        }
    }

    pub(crate) fn annotations(&self) -> Annotations {
        self.edited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or_else(|| Annotations {
                rating: self
                    .user_rating
                    .filter(|rating| (1..=5).contains(rating))
                    .unwrap_or(0),
                favourite: self.starred.is_some(),
            })
    }

    fn set_annotations(&self, annotations: Annotations) {
        *self
            .edited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(annotations);
    }
}

#[derive(Clone, Copy, Default, Serialize)]
pub(crate) struct Annotations {
    pub rating: u8,
    pub favourite: bool,
}

#[derive(Serialize)]
pub(crate) struct SongAnnotations {
    id: String,
    #[serde(flatten)]
    annotations: Annotations,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "field", content = "value", rename_all = "lowercase")]
pub(crate) enum AnnotationEdit {
    Rating(u8),
    Favourite(bool),
}

#[derive(Eq, Hash, PartialEq)]
struct SongTags([String; 3]);

impl SongTags {
    fn new(title: &str, artist: &str, album: &str) -> Option<Self> {
        let values = [title.trim(), artist.trim(), album.trim()];
        values
            .iter()
            .all(|value| !value.is_empty())
            .then(|| Self(values.map(str::to_lowercase)))
    }
}

#[derive(Default)]
pub(crate) struct Catalog {
    songs: Vec<RemoteSong>,
    paths: HashMap<PathBuf, Option<usize>>,
    tags: HashMap<SongTags, Option<usize>>,
    timeline: bool,
}

impl Catalog {
    pub fn is_empty(&self) -> bool {
        self.songs.is_empty()
    }

    pub fn song_for_url(
        &self,
        url: &str,
        title: &str,
        artist: &str,
        album: &str,
    ) -> Option<&RemoteSong> {
        self.song_for_audio_url(url)
            .or_else(|| self.song_for_tags(title, artist, album))
    }

    pub fn song_for_audio_url(&self, url: &str) -> Option<&RemoteSong> {
        self.song_for_path(&decode_path(url.strip_prefix("/library/audio/")?)?)
    }

    pub fn song_for_tags(&self, title: &str, artist: &str, album: &str) -> Option<&RemoteSong> {
        let tags = SongTags::new(title, artist, album)?;
        self.tags
            .get(&tags)
            .copied()
            .flatten()
            .map(|index| &self.songs[index])
    }

    fn song_for_path(&self, path: &Path) -> Option<&RemoteSong> {
        self.paths
            .get(path)
            .copied()
            .flatten()
            .map(|index| &self.songs[index])
    }

    async fn song_for_token(
        &self,
        usage: &LibraryUsage,
        token: &str,
    ) -> Result<Option<&RemoteSong>> {
        let Some(path) = decode_path(token) else {
            return Ok(None);
        };
        if let Some(song) = self.song_for_path(&path) {
            return Ok(Some(song));
        }
        if self.songs.is_empty() {
            return Ok(None);
        }
        let audio = format!("/library/audio/{token}");
        let inventory = usage.snapshot().await?;
        Ok(inventory
            .songs
            .iter()
            .find(|song| song.url == audio)
            .and_then(|song| self.song_for_url(&audio, &song.title, &song.artist, &song.album)))
    }

    fn add(&mut self, settings: &Settings, song: RemoteSong) {
        let index = self.songs.len();
        if let Some(path) = song
            .path
            .as_deref()
            .and_then(|path| settings.relative_path(path))
        {
            self.paths
                .entry(path)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(index));
        }
        if let Some(album) = song.album.as_deref() {
            let artist = song.artist.as_deref();
            let display_artist = song
                .display_artist
                .as_deref()
                .filter(|display| Some(*display) != artist);
            for artist in [artist, display_artist].into_iter().flatten() {
                if let Some(tags) = SongTags::new(&song.title, artist, album) {
                    self.tags
                        .entry(tags)
                        .and_modify(|entry| {
                            if *entry != Some(index) {
                                *entry = None;
                            }
                        })
                        .or_insert(Some(index));
                }
            }
        }
        self.songs.push(song);
    }
}

struct State {
    settings: Option<Arc<Settings>>,
    catalog: Arc<Catalog>,
    refresh_at: Instant,
    refresh_in_flight: Option<watch::Receiver<()>>,
    annotation_revision: u64,
}

#[derive(Clone)]
pub struct Navidrome {
    client: Client,
    streaming: Client,
    state: Arc<Mutex<State>>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaybackState {
    Playing,
    Paused,
    Stopped,
}

#[derive(Deserialize)]
pub struct PlaybackReport {
    state: PlaybackState,
    position_ms: u64,
    rate: f32,
}

impl Navidrome {
    pub async fn new(store: &Store) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .redirect(redirect::Policy::none())
                .user_agent(concat!("kanade/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(4))
                .build()?,
            streaming: Client::builder()
                .redirect(redirect::Policy::none())
                .user_agent(concat!("kanade/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(4))
                .read_timeout(Duration::from_secs(20))
                .build()?,
            state: Arc::new(Mutex::new(State {
                settings: store.navidrome_settings().await?.map(Arc::new),
                catalog: Arc::default(),
                refresh_at: Instant::now(),
                refresh_in_flight: None,
                annotation_revision: 0,
            })),
        })
    }

    pub async fn configure(&self, store: &Store, settings: Option<Settings>) -> Result<()> {
        let mut state = self.state.lock().await;
        store.save_navidrome_settings(settings.clone()).await?;
        *state = State {
            settings: settings.map(Arc::new),
            catalog: Arc::default(),
            refresh_at: Instant::now(),
            refresh_in_flight: None,
            annotation_revision: 0,
        };
        Ok(())
    }

    pub async fn ping(&self, settings: &Settings) -> Result<()> {
        self.request(settings, "ping", &[]).await?;
        Ok(())
    }

    pub(crate) async fn collections(&self, account: &Settings) -> Result<Vec<(String, String)>> {
        Ok(self
            .request(account, "getPlaylists", &[])
            .await?
            .playlists
            .map(|list| list.playlist.into_iter().map(|p| (p.id, p.name)).collect())
            .unwrap_or_default())
    }

    pub(crate) async fn collection(
        &self,
        account: &Settings,
        id: &str,
        album: bool,
    ) -> Result<Collection> {
        let endpoint = if album { "getAlbum" } else { "getPlaylist" };
        let result = self.request(account, endpoint, &[("id", id)]).await?;
        let (name, entries) = if album {
            let album = result.album.context("Navidrome omitted the album")?;
            (album.name, album.song)
        } else {
            let playlist = result.playlist.context("Navidrome omitted the playlist")?;
            (playlist.name, playlist.entry)
        };
        Ok(Collection {
            name,
            songs: entries
                .into_iter()
                .map(|s| {
                    let annotations = s.annotations();
                    crate::recommendations::model::Song {
                        title: s.title,
                        artist: s.display_artist.or(s.artist).unwrap_or_default(),
                        album: s.album.unwrap_or_default(),
                        remote_album: s.album_id.unwrap_or_default(),
                        duration: s.duration.unwrap_or_default(),
                        art: s.cover_art.as_deref().map(cover_url).unwrap_or_default(),
                        remote: s.id,
                        rating: annotations.rating,
                        favourite: annotations.favourite,
                        ..Default::default()
                    }
                })
                .collect(),
        })
    }

    pub(crate) async fn scrobble_stream(&self, id: &str) -> Result<()> {
        let account = self
            .recommendation_account()
            .await
            .context("No Navidrome connection")?;
        self.request(&account, "scrobble", &[("id", id), ("submission", "true")])
            .await?;
        Ok(())
    }

    pub(crate) async fn remote_song_annotations(
        &self,
        id: &str,
    ) -> Result<Option<SongAnnotations>> {
        let Some(account) = self.recommendation_account().await else {
            return Ok(None);
        };
        Ok(self
            .request(&account, "getSong", &[("id", id)])
            .await?
            .song
            .map(|song| song.annotated_song()))
    }

    pub(crate) async fn stream(
        &self,
        id: &str,
        range: Option<&reqwest::header::HeaderValue>,
        compatible: bool,
    ) -> Result<reqwest::Response> {
        let account = self
            .recommendation_account()
            .await
            .context("No Navidrome connection")?;
        let format = if compatible { "mp3" } else { "raw" };
        self.send_with_range(&account, "stream", &[("id", id), ("format", format)], range)
            .await
    }

    async fn send(
        &self,
        settings: &Settings,
        endpoint: &str,
        pairs: &[(&str, &str)],
    ) -> Result<reqwest::Response> {
        self.send_with_range(settings, endpoint, pairs, None).await
    }

    async fn send_with_range(
        &self,
        settings: &Settings,
        endpoint: &str,
        pairs: &[(&str, &str)],
        range: Option<&reqwest::header::HeaderValue>,
    ) -> Result<reqwest::Response> {
        let url = Url::parse(&settings.url)?.join(&format!("rest/{endpoint}.view"))?;
        let salt = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            crate::random::<16>()?,
        );
        let mut token = Md5::new();
        token.update(settings.password.as_bytes());
        token.update(salt.as_bytes());
        let token = token
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let client = if endpoint == "stream" {
            &self.streaming
        } else {
            &self.client
        };
        let mut request = client
            .get(url)
            .query(&[
                ("u", settings.username.as_str()),
                ("t", &token),
                ("s", &salt),
                ("v", "1.16.1"),
                ("c", "kanade"),
                ("f", "json"),
            ])
            .query(pairs);
        if let Some(range) = range {
            request = request.header(reqwest::header::RANGE, range);
        }
        let response = request
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Could not connect to Navidrome")?;
        if !response.status().is_success()
            && response.status() != reqwest::StatusCode::RANGE_NOT_SATISFIABLE
        {
            bail!("Navidrome returned HTTP {}.", response.status());
        }
        Ok(response)
    }

    async fn request(
        &self,
        settings: &Settings,
        endpoint: &str,
        pairs: &[(&str, &str)],
    ) -> Result<Payload> {
        let response = self.send(settings, endpoint, pairs).await?;
        let envelope: Envelope = response
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Invalid response from Navidrome")?;
        if envelope.result.status != "ok" {
            let code = envelope.result.error.map_or(0, |error| error.code);
            return Err(Rejected(code).into());
        }
        Ok(envelope.result)
    }

    async fn load_catalog(&self, settings: &Settings) -> Result<Catalog> {
        // Use short pages so this also works with servers that cap the search3 page size.
        const PAGE: usize = 500;
        let mut offset = 0usize;
        let mut catalog = Catalog::default();
        let mut seen = HashSet::new();
        loop {
            let page = self
                .request(
                    settings,
                    "search3",
                    &[
                        ("query", ""),
                        ("albumCount", "0"),
                        ("artistCount", "0"),
                        ("songCount", &PAGE.to_string()),
                        ("songOffset", &offset.to_string()),
                    ],
                )
                .await?
                .search_result3
                .song;
            if page.is_empty() {
                break;
            }
            offset += page.len();
            let mut advanced = false;
            for song in page {
                if !seen.insert(song.id.clone()) {
                    continue;
                }
                advanced = true;
                catalog.add(settings, song);
            }
            if !advanced {
                break;
            }
        }
        catalog.timeline = self
            .request(settings, "getOpenSubsonicExtensions", &[])
            .await
            .is_ok_and(|result| {
                result
                    .extensions
                    .iter()
                    .any(|extension| extension.name == "playbackReport")
            });
        Ok(catalog)
    }

    async fn snapshot(&self, reload: bool) -> (Option<Arc<Settings>>, Arc<Catalog>) {
        let (settings, catalog, refresh) = {
            let mut state = self.state.lock().await;
            if state.refresh_in_flight.is_none()
                && (reload || Instant::now() >= state.refresh_at)
                && let Some(settings) = state.settings.clone()
            {
                let (done, wait) = watch::channel(());
                state.refresh_in_flight = Some(wait);
                let revision = state.annotation_revision;
                let navidrome = self.clone();
                tokio::spawn(async move {
                    navidrome.refresh_catalog(settings, revision).await;
                    done.send_replace(());
                });
            }
            (
                state.settings.clone(),
                state.catalog.clone(),
                state.refresh_in_flight.clone(),
            )
        };
        if let Some(mut refresh) = refresh
            && (reload || catalog.is_empty())
        {
            let wait = Duration::from_secs(if reload { 8 } else { 2 });
            if tokio::time::timeout(wait, refresh.changed()).await.is_ok() {
                let state = self.state.lock().await;
                return (state.settings.clone(), state.catalog.clone());
            }
        }
        (settings, catalog)
    }

    async fn refresh_catalog(&self, settings: Arc<Settings>, revision: u64) {
        let result = self.load_catalog(&settings).await;
        let mut state = self.state.lock().await;
        if state
            .settings
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, &settings))
        {
            return;
        }
        state.refresh_in_flight = None;
        if state.annotation_revision != revision {
            state.refresh_at = Instant::now();
            return;
        }
        let seconds = match result {
            Ok(catalog) => {
                state.catalog = Arc::new(catalog);
                60
            }
            Err(error) => {
                eprintln!("Refresh Navidrome library: {error:#}");
                30
            }
        };
        state.refresh_at = Instant::now() + Duration::from_secs(seconds);
    }

    pub async fn recommendation_account(&self) -> Option<Arc<Settings>> {
        self.state.lock().await.settings.clone()
    }
    pub async fn recommendation_library(
        &self,
        account: &Settings,
        root: &Path,
    ) -> Result<Vec<crate::recommendations::model::Song>> {
        let catalog = self.load_catalog(account).await?;
        let favourites = self
            .request(account, "getStarred2", &[])
            .await
            .ok()
            .and_then(|r| r.starred2)
            .map(|r| {
                r.artist
                    .into_iter()
                    .filter_map(|a| a["id"].as_str().map(String::from))
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        Ok(catalog
            .songs
            .iter()
            .map(|s| {
                let path = s.path.as_deref().and_then(|p| account.relative_path(p));
                let local = path
                    .as_ref()
                    .filter(|p| root.join(p).is_file())
                    .and_then(|p| crate::worker::playback::audio_url(root, &root.join(p)))
                    .unwrap_or_default();
                let last = s
                    .played
                    .as_deref()
                    .and_then(|p| chrono::DateTime::parse_from_rfc3339(p).ok())
                    .map_or(0, |p| p.timestamp());
                crate::recommendations::model::Song {
                    title: s.title.clone(),
                    artist: s.artist.clone().unwrap_or_default(),
                    album: s.album.clone().unwrap_or_default(),
                    remote_album: s.album_id.clone().unwrap_or_default(),
                    remote: s.id.clone(),
                    art: if local.is_empty() {
                        s.cover_art
                            .as_ref()
                            .map(|id| {
                                format!(
                                    "/discover/artwork?{}",
                                    url::form_urlencoded::Serializer::new(String::new())
                                        .append_pair("id", id)
                                        .finish()
                                )
                            })
                            .unwrap_or_default()
                    } else {
                        String::new()
                    },
                    local,
                    duration: s.duration.unwrap_or(0),
                    genre: s.genre.clone().unwrap_or_default(),
                    mbid: s.music_brainz_id.clone().unwrap_or_default(),
                    artist_mbid: s
                        .artists
                        .first()
                        .and_then(|a| a["musicBrainzId"].as_str())
                        .unwrap_or_default()
                        .into(),
                    isrc: s.isrc.first().cloned().unwrap_or_default(),
                    plays: s.play_count.unwrap_or(0).max(u32::from(last > 0)),
                    last,
                    favourite: s.annotations().favourite,
                    rating: s.annotations().rating,
                    temporary: path
                        .is_some_and(|p| p.starts_with(crate::recommendations::trials::DIR)),
                    artist_favourite: s
                        .artist_id
                        .as_ref()
                        .is_some_and(|id| favourites.contains(id)),
                    ..Default::default()
                }
            })
            .collect())
    }
    pub async fn sync_recommendation(
        &self,
        settings: &Settings,
        name: &str,
        previous: Option<&str>,
        ids: &[&str],
    ) -> Result<String> {
        // Reserve a stable staging name so a lost create response can be recovered without
        // adopting an unrelated playlist with the same display name.
        let identity = <sha2::Sha256 as sha2::Digest>::digest(serde_json::to_vec(&(
            &settings.url,
            &settings.username,
            name,
        ))?);
        let marker = format!("kanade managed playlist {:x}", identity);
        let staging = format!("{name} [{}]", &marker[marker.len() - 16..]);
        let replace = async |id: &str| {
            let mut pairs = vec![("playlistId", id)];
            pairs.extend(ids.iter().map(|id| ("songId", *id)));
            self.request(settings, "createPlaylist", &pairs).await
        };
        let publish = async |id: &str| {
            self.request(
                settings,
                "updatePlaylist",
                &[("playlistId", id), ("name", name), ("comment", &marker)],
            )
            .await
        };
        if let Some(id) = previous {
            match replace(id).await {
                Ok(_) => {
                    publish(id).await?;
                    return Ok(id.to_owned());
                }
                Err(e) if e.downcast_ref::<Rejected>().is_some_and(|r| r.0 == 70) => {}
                Err(e) => return Err(e),
            }
        }
        let existing = self
            .request(settings, "getPlaylists", &[])
            .await?
            .playlists
            .and_then(|list| {
                list.playlist.into_iter().find(|p| {
                    p.owner.as_deref() == Some(settings.username.as_str())
                        && (p.comment.as_deref() == Some(&marker) || p.name == staging)
                })
            });
        let id = if let Some(p) = existing {
            replace(&p.id).await?;
            p.id
        } else {
            let mut pairs = vec![("name", staging.as_str())];
            pairs.extend(ids.iter().map(|id| ("songId", *id)));
            self.request(settings, "createPlaylist", &pairs)
                .await?
                .playlist
                .context("Navidrome omitted the playlist ID")?
                .id
        };
        publish(&id).await?;
        Ok(id)
    }
    pub async fn recommendation_artwork(&self, id: &str) -> Result<(String, Vec<u8>)> {
        let account = self
            .recommendation_account()
            .await
            .context("No Navidrome connection")?;
        let mut response = self
            .send(&account, "getCoverArt", &[("id", id), ("size", "250")])
            .await?;
        let kind = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .to_owned();
        anyhow::ensure!(
            matches!(kind.as_str(), "image/jpeg" | "image/png" | "image/webp"),
            "Unexpected cover format"
        );
        let mut bytes = vec![];
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            anyhow::ensure!(
                bytes.len() + chunk.len() < 4 * 1024 * 1024,
                "Cover too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok((kind, bytes))
    }
    pub async fn scan_recommendations(&self, settings: &Settings) -> Result<()> {
        self.request(settings, "startScan", &[]).await?;
        Ok(())
    }

    pub async fn catalog(&self, reload: bool) -> Arc<Catalog> {
        self.snapshot(reload).await.1
    }

    pub async fn song_annotations(
        &self,
        usage: &LibraryUsage,
        token: &str,
    ) -> Result<Option<SongAnnotations>> {
        let (settings, catalog) = self.snapshot(false).await;
        let Some(settings) = settings else {
            return Ok(None);
        };
        let Some(song) = catalog.song_for_token(usage, token).await? else {
            return Ok(None);
        };
        let current = self
            .request(&settings, "getSong", &[("id", song.id())])
            .await;
        match current {
            Ok(current) => Ok(current.song.as_ref().map(RemoteSong::annotated_song)),
            Err(error) => {
                eprintln!("Refresh Navidrome song annotations: {error:#}");
                Ok(Some(song.annotated_song()))
            }
        }
    }

    pub async fn edit_annotation(
        &self,
        usage: &LibraryUsage,
        token: &str,
        edit: AnnotationEdit,
    ) -> Result<Option<SongAnnotations>> {
        let (settings, catalog) = self.snapshot(false).await;
        let Some(settings) = settings else {
            return Ok(None);
        };
        let Some(song) = catalog.song_for_token(usage, token).await? else {
            return Ok(None);
        };
        self.edit_song(&settings, song.id(), edit).await
    }

    pub async fn edit_by_id(
        &self,
        id: &str,
        edit: AnnotationEdit,
    ) -> Result<Option<SongAnnotations>> {
        let (settings, _) = self.snapshot(false).await;
        let Some(settings) = settings else {
            return Ok(None);
        };
        self.edit_song(&settings, id, edit).await
    }

    pub async fn favourite_recommendation(&self, account: &Arc<Settings>, id: &str) -> Result<()> {
        self.snapshot(true).await;
        self.edit_song(account, id, AnnotationEdit::Favourite(true))
            .await?
            .context("The recommended song is no longer in this Navidrome library")?;
        Ok(())
    }

    async fn edit_song(
        &self,
        settings: &Arc<Settings>,
        id: &str,
        edit: AnnotationEdit,
    ) -> Result<Option<SongAnnotations>> {
        // Serialize writes with reconfiguration and update the same cache used by page rendering.
        let mut state = self.state.lock().await;
        if state
            .settings
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, settings))
        {
            return Ok(None);
        }
        let current = state.catalog.songs.iter().find(|current| current.id == id);
        let Some(current) = current else {
            return Ok(None);
        };
        let mut annotations = current.annotations();
        match edit {
            AnnotationEdit::Rating(rating) => {
                self.request(
                    settings,
                    "setRating",
                    &[("id", id), ("rating", &rating.to_string())],
                )
                .await?;
                annotations.rating = rating;
            }
            AnnotationEdit::Favourite(favourite) => {
                let endpoint = if favourite { "star" } else { "unstar" };
                self.request(settings, endpoint, &[("id", id)]).await?;
                annotations.favourite = favourite;
            }
        }
        current.set_annotations(annotations);
        let result = current.annotated_song();
        state.annotation_revision = state.annotation_revision.wrapping_add(1);
        Ok(Some(result))
    }

    pub async fn report(
        &self,
        usage: &LibraryUsage,
        token: &str,
        report: PlaybackReport,
    ) -> Result<()> {
        let (settings, catalog) = self.snapshot(false).await;
        let Some(settings) = settings.filter(|settings| settings.report_playback) else {
            return Ok(());
        };
        let Some(song) = catalog.song_for_token(usage, token).await? else {
            return Ok(());
        };
        if catalog.timeline {
            let state = match report.state {
                PlaybackState::Playing => "playing",
                PlaybackState::Paused => "paused",
                PlaybackState::Stopped => "stopped",
            };
            self.request(
                &settings,
                "reportPlayback",
                &[
                    ("mediaId", &song.id),
                    ("mediaType", "song"),
                    ("positionMs", &report.position_ms.to_string()),
                    ("state", state),
                    ("playbackRate", &report.rate.clamp(0.25, 4.0).to_string()),
                    ("ignoreScrobble", "true"),
                ],
            )
            .await?;
        } else if report.state == PlaybackState::Playing {
            self.request(
                &settings,
                "scrobble",
                &[
                    ("id", &song.id),
                    ("submission", "false"),
                    ("position", &(report.position_ms / 1000).to_string()),
                ],
            )
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod recommendation_tests {
    use super::*;
    use axum::{Json, Router, extract::RawQuery, routing::get};
    use serde_json::json;
    #[tokio::test]
    async fn replaces_ordered_playlist_by_saved_id() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let calls = Arc::new(SyncMutex::new(Vec::new()));
        let captured = calls.clone();
        let server=Router::new().route("/rest/updatePlaylist.view",get(||async{Json(json!({"subsonic-response":{"status":"ok"}}))})).route("/rest/getPlaylists.view",get(||async{Json(json!({"subsonic-response":{"status":"ok","playlists":{"playlist":[{"id":"personal","name":"Discover","owner":"test"}]}}}))})).route("/rest/createPlaylist.view",get(move|RawQuery(q):RawQuery|{let captured=captured.clone();async move{
 captured.lock().unwrap().push(url::form_urlencoded::parse(q.unwrap().as_bytes()).into_owned().filter(|(k,_)|matches!(k.as_str(),"playlistId"|"name"|"songId")).collect::<Vec<_>>());
 Json(json!({"subsonic-response":{"status":"ok","playlist":{"id":"persisted"}}}))}}));
        let task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path()).await?;
        let nd = Navidrome::new(&db).await?;
        let settings = Settings {
            url: format!("http://{addr}/"),
            username: "test".into(),
            password: "test".into(),
            path_prefix: String::new(),
            report_playback: false,
        };
        let id = nd
            .sync_recommendation(&settings, "Discover", None, &["a", "b"])
            .await?;
        nd.sync_recommendation(&settings, "Discover", Some(&id), &["b", "c"])
            .await?;
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0][0].0, "name");
        assert_eq!(
            calls[1],
            vec![
                ("playlistId".into(), id),
                ("songId".into(), "b".into()),
                ("songId".into(), "c".into())
            ]
        );
        task.abort();
        Ok(())
    }
}
