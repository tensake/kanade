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
    #[serde(default)]
    search_result3: SearchResult,
    #[serde(rename = "openSubsonicExtensions", default)]
    extensions: Vec<Extension>,
}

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
    display_artist: Option<String>,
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
                .user_agent(concat!("AudioAudit/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(4))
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

    async fn request(
        &self,
        settings: &Settings,
        endpoint: &str,
        pairs: &[(&str, &str)],
    ) -> Result<Payload> {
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
        let response = self
            .client
            .get(url)
            .query(&[
                ("u", settings.username.as_str()),
                ("t", &token),
                ("s", &salt),
                ("v", "1.16.1"),
                ("c", "Audio Audit"),
                ("f", "json"),
            ])
            .query(pairs)
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Could not connect to Navidrome")?;
        if !response.status().is_success() {
            bail!("Navidrome returned HTTP {}.", response.status());
        }
        let envelope: Envelope = response
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Invalid response from Navidrome")?;
        if envelope.result.status != "ok" {
            let code = envelope.result.error.map_or(0, |error| error.code);
            bail!("Navidrome rejected the request (Subsonic error {code}).");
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
