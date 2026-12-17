use base64::{Engine, engine::general_purpose::STANDARD};
use std::{collections::HashSet, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use reqwest::header::LOCATION;
use serde::Deserialize;
use serde_json::Value;
use url::Url;
use ytmusicapi::SearchFilter;

use super::{
    Album, Catalog, Credit, ReleaseMetadata, Track, credits, rows, sidecars, source, text,
};
use crate::recommendations::{model::Song, providers::Providers};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Spotify,
    SoundCloud,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Artist,
    Album,
    Song,
}

#[derive(Clone)]
pub(crate) struct Link {
    url: Url,
    provider: Provider,
}

pub(crate) struct Candidate {
    pub url: String,
    pub title: String,
    pub detail: String,
    pub artwork: Option<String>,
}

pub(crate) struct Matches {
    pub title: String,
    pub query: String,
    pub kind: &'static str,
    pub candidates: Vec<Candidate>,
    pub fallback_label: &'static str,
    pub search_failed: bool,
    pub prefer_catalog: bool,
}

#[derive(Deserialize)]
struct Embed {
    title: String,
    author_name: Option<String>,
    thumbnail_url: Option<String>,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Song => "song",
        }
    }
}

impl Link {
    pub fn parse(input: &str) -> Option<Self> {
        if input.len() > 2048 {
            return None;
        }
        let mut url = Url::parse(&input.trim().replacen(r"https\://", "https://", 1)).ok()?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return None;
        }
        let (provider, host) = match url.host_str()? {
            "open.spotify.com" => (Provider::Spotify, "open.spotify.com"),
            "spotify.link" => (Provider::Spotify, "spotify.link"),
            "spoti.fi" => (Provider::Spotify, "spoti.fi"),
            "soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com" => {
                (Provider::SoundCloud, "soundcloud.com")
            }
            "on.soundcloud.com" => (Provider::SoundCloud, "on.soundcloud.com"),
            "snd.sc" => (Provider::SoundCloud, "snd.sc"),
            _ => return None,
        };
        url.set_host(Some(host)).ok()?;
        url.set_fragment(None);
        if matches!(host, "open.spotify.com" | "soundcloud.com") {
            url.set_query(None);
        }
        Some(Self { url, provider })
    }

    fn kind(&self) -> Option<Kind> {
        let mut parts = self.url.path().trim_matches('/').split('/');
        let first = parts.next().filter(|part| !part.is_empty())?;
        match self.url.host_str()? {
            "open.spotify.com" => {
                let category = if first.starts_with("intl-") {
                    parts.next()?
                } else {
                    first
                };
                let id = parts.next()?;
                if id.len() != 22
                    || !id.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    || parts.next().is_some()
                {
                    return None;
                }
                match category {
                    "artist" => Some(Kind::Artist),
                    "album" => Some(Kind::Album),
                    "track" => Some(Kind::Song),
                    _ => None,
                }
            }
            "soundcloud.com" => match (parts.next(), parts.next(), parts.next()) {
                (None, None, None) => Some(Kind::Artist),
                (Some("sets"), Some(slug), None) if !slug.is_empty() => Some(Kind::Album),
                (Some(slug), None, None)
                    if !matches!(
                        slug,
                        "" | "sets"
                            | "tracks"
                            | "albums"
                            | "popular-tracks"
                            | "reposts"
                            | "likes"
                            | "followers"
                            | "following"
                    ) =>
                {
                    Some(Kind::Song)
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub fn url(&self) -> String {
        self.url.to_string()
    }

    pub fn artist(&self) -> bool {
        self.kind() == Some(Kind::Artist)
    }

    pub fn watch_url(&self) -> Option<String> {
        (self.is_short() || matches!(self.kind(), Some(Kind::Artist | Kind::Album)))
            .then(|| self.url.to_string())
    }

    pub fn soundcloud_track(input: &str) -> Option<String> {
        let link = Self::parse(input)?;
        (link.provider == Provider::SoundCloud && link.kind() == Some(Kind::Song))
            .then(|| link.url.into())
    }

    fn is_short(&self) -> bool {
        matches!(
            self.url.host_str(),
            Some("spotify.link" | "spoti.fi" | "on.soundcloud.com" | "snd.sc")
        )
    }

    pub fn accepts_match(&self, selected: &str, watch: bool) -> bool {
        let kind = match source::Source::parse(selected) {
            Ok(source::Source::Artist(_) | source::Source::Handle(_)) => Kind::Artist,
            Ok(source::Source::Album(_) | source::Source::Playlist(_)) => Kind::Album,
            Err(_) if source::song_link(selected).is_some() => Kind::Song,
            Err(_) => return false,
        };
        (!watch || matches!(kind, Kind::Artist | Kind::Album))
            && (self.kind() == Some(kind) || self.is_short())
    }
}

impl Catalog {
    pub async fn secondary_watch_url(&self, link: Link) -> Result<String> {
        self.resolve_secondary(link)
            .await?
            .watch_url()
            .context("Use an artist or album link to add a watch.")
    }

    async fn resolve_secondary(&self, mut link: Link) -> Result<Link> {
        for _ in 0..4 {
            if !link.is_short() {
                return Ok(link);
            }
            let response = self.http.get(link.url.clone()).send().await?;
            let target = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok());
            let next = target
                .and_then(|target| link.url.join(target).ok())
                .and_then(|url| Link::parse(url.as_str()))
                .filter(|next| next.provider == link.provider);
            ensure!(
                response.status().is_redirection(),
                "Could not open this share link."
            );
            link = next.context("The share link did not lead to an artist, album, or song.")?;
        }
        bail!("The share link redirected too many times.")
    }

    async fn spotify_entity(&self, path: &str) -> Option<Value> {
        let path = path.trim_matches('/');
        let path = if path.starts_with("intl-") {
            path.split_once('/')?.1
        } else {
            path
        };
        let html = self.spotify_page(&format!("embed/{path}")).await?;
        let data = html
            .split_once(r#"<script id="__NEXT_DATA__""#)?
            .1
            .split_once('>')?
            .1
            .split_once("</script>")?
            .0;
        let mut data = serde_json::from_str::<Value>(data).ok()?;
        data.pointer_mut("/props/pageProps/state/data/entity")
            .map(Value::take)
    }

    async fn spotify_page(&self, path: &str) -> Option<String> {
        let mut response = self
            .http
            .get(format!("https://open.spotify.com/{path}"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > 2 * 1024 * 1024 {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body).ok()
    }

    async fn spotify_embed(&self, link: &Link) -> Option<Embed> {
        let entity = self.spotify_entity(link.url.path()).await?;
        let title = entity["title"].as_str()?.to_owned();
        let author_name = entity
            .pointer("/artists/0/name")
            .or_else(|| entity.get("subtitle"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        Some(Embed {
            title,
            author_name,
            thumbnail_url: None,
        })
    }

    pub async fn secondary_matches(
        &self,
        link: Link,
        query: Option<&str>,
        watch: bool,
    ) -> Result<Matches> {
        let link = self
            .resolve_secondary(link)
            .await
            .context("Could not resolve the share link")?;
        let kind = link
            .kind()
            .context("Paste a Spotify or SoundCloud artist, album, or song link.")?;
        ensure!(
            !watch || matches!(kind, Kind::Artist | Kind::Album),
            "Use an artist or album link to add a watch."
        );
        let endpoint = match link.provider {
            Provider::Spotify => "https://open.spotify.com/oembed",
            Provider::SoundCloud => "https://soundcloud.com/oembed",
        };
        let query = query.map(str::trim).filter(|query| !query.is_empty());
        let metadata = async {
            if link.provider == Provider::Spotify
                && kind != Kind::Artist
                && let Some(embed) = self.spotify_embed(&link).await
            {
                return Ok(embed);
            }
            self.http
                .get(endpoint)
                .timeout(Duration::from_secs(7))
                .query(&[("url", link.url.as_str()), ("format", "json")])
                .send()
                .await?
                .error_for_status()?
                .json::<Embed>()
                .await
        };
        let (title, artist) = match metadata.await {
            Ok(embed) => {
                let artist = embed.author_name.filter(|name| !name.trim().is_empty());
                let title = artist
                    .as_ref()
                    .filter(|_| link.provider == Provider::SoundCloud && kind != Kind::Artist)
                    .and_then(|name| embed.title.strip_suffix(&format!(" by {name}")))
                    .unwrap_or(&embed.title);
                (title.trim().chars().take(250).collect::<String>(), artist)
            }
            Err(_) => (String::new(), None),
        };
        let automatic = query.is_none();
        let expected_artist = artist
            .as_deref()
            .filter(|_| query.is_none())
            .map(str::to_lowercase);
        let expected_title = query.is_none().then(|| title.to_lowercase());
        let query = match (query, title.is_empty(), artist) {
            (Some(query), _, _) => query.chars().take(250).collect(),
            (None, false, Some(artist)) if kind != Kind::Artist => {
                format!("{title} {artist}").chars().take(250).collect()
            }
            (None, _, _) => title.clone(),
        };
        let mut candidates = Vec::new();
        let mut search_failed = false;
        if !query.is_empty() {
            let filter = match kind {
                Kind::Artist => SearchFilter::Artists,
                Kind::Album => SearchFilter::Albums,
                Kind::Song => SearchFilter::Songs,
            };
            let results = self.api.search(&query, Some(filter), None, 10, false).await;
            search_failed = results.is_err();
            let results = results.unwrap_or_default();
            let mut seen = HashSet::new();
            for row in results {
                let id = text(&row["browseId"]);
                let (url, name) = match kind {
                    Kind::Artist if source::channel(id) => (
                        source::Source::Artist(id.into()).url(),
                        text(&row["artist"]),
                    ),
                    Kind::Album if source::album(id) => {
                        (source::Source::Album(id.into()).url(), text(&row["title"]))
                    }
                    Kind::Song if source::video(text(&row["videoId"])) => (
                        format!("{}/watch?v={}", source::BASE, text(&row["videoId"])),
                        text(&row["title"]),
                    ),
                    _ => continue,
                };
                if name.trim().is_empty() || !seen.insert(url.clone()) {
                    continue;
                }
                let artists = credits(&row["artists"]);
                let rank = (
                    expected_artist.as_ref().is_some_and(|expected| {
                        artists
                            .iter()
                            .any(|credit| credit.name.trim().to_lowercase() == *expected)
                    }),
                    expected_title
                        .as_ref()
                        .is_some_and(|expected| name.trim().to_lowercase() == *expected),
                );
                let artists = artists
                    .into_iter()
                    .map(|credit| credit.name)
                    .collect::<Vec<_>>()
                    .join(", ");
                let detail = [
                    artists.as_str(),
                    text(&row["album"]["name"]),
                    text(&row["year"]),
                    text(&row["duration"]),
                ]
                .into_iter()
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
                candidates.push((
                    rank,
                    Candidate {
                        url,
                        title: name.to_owned(),
                        detail,
                        artwork: sidecars::album_thumbnail_url(&row["thumbnails"]).map(Into::into),
                    },
                ));
            }
        }
        candidates.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
        let prefer_catalog = automatic
            && link.provider == Provider::SoundCloud
            && !candidates.iter().any(|((artist, title), _)| {
                *title && (kind == Kind::Artist || expected_artist.is_none() || *artist)
            });
        Ok(Matches {
            title,
            query,
            kind: kind.label(),
            search_failed,
            prefer_catalog,
            fallback_label: match link.provider {
                Provider::Spotify => {
                    if kind == Kind::Song {
                        "Match this song automatically"
                    } else {
                        "Use Spotify track list"
                    }
                }
                Provider::SoundCloud => {
                    if watch {
                        "Use SoundCloud catalog"
                    } else {
                        "Use SoundCloud directly"
                    }
                }
            },
            candidates: candidates
                .into_iter()
                .take(10)
                .map(|(_, candidate)| candidate)
                .collect(),
        })
    }
}

pub(crate) struct SecondaryCatalog {
    pub name: String,
    pub artwork: Option<Url>,
    pub albums: Vec<Album>,
    pub artist: bool,
}

const MAX_SECONDARY_TRACKS: usize = 200;

fn named_credit(name: &str) -> Vec<Credit> {
    (!name.trim().is_empty())
        .then(|| Credit {
            name: name.trim().into(),
            id: None,
        })
        .into_iter()
        .collect()
}

fn artwork(input: &str) -> Option<Url> {
    Url::parse(input)
        .ok()
        .filter(|url| url.scheme() == "https" && url.host_str().is_some())
}

fn spotify_track(row: &Value, owner: &str) -> Option<Track> {
    let title = row["title"].as_str()?.trim();
    if title.is_empty()
        || row["entityType"]
            .as_str()
            .is_some_and(|kind| kind != "track")
    {
        return None;
    }
    let artists = row["subtitle"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(owner)
        .split(", ")
        .flat_map(named_credit)
        .collect::<Vec<_>>();
    Some(Track {
        video: String::new(),
        soundcloud: None,
        title: title.into(),
        artists,
        available: false,
        duration: row["duration"]
            .as_u64()
            .map(|value| value.saturating_add(500) / 1000),
    })
}

fn spotify_album(entity: &Value, kind: Kind) -> Option<Album> {
    let title = entity["title"].as_str()?.trim();
    let owner = match kind {
        Kind::Artist => title,
        Kind::Album => text(&entity["subtitle"]),
        Kind::Song => text(&entity["artists"][0]["name"]),
    };
    let image = rows(&entity["visualIdentity"]["image"])
        .iter()
        .filter_map(|row| artwork(text(&row["url"])))
        .next();
    let source = if kind == Kind::Song {
        std::slice::from_ref(entity)
    } else {
        rows(&entity["trackList"])
    };
    let tracks = source
        .iter()
        .filter_map(|row| spotify_track(row, owner))
        .collect();
    Some(Album {
        release: ReleaseMetadata {
            id: text(&entity["id"]).into(),
            kind: (kind != Kind::Artist).then(|| {
                if kind == Kind::Album {
                    "Album".into()
                } else {
                    "Single".into()
                }
            }),
            year: None,
        },
        title: if kind == Kind::Artist {
            "Popular tracks".into()
        } else {
            title.into()
        },
        artists: named_credit(owner),
        tracks,
        cover: image.clone(),
        thumbnail: image,
    })
}

async fn soundcloud_embed(http: &reqwest::Client, url: &str) -> Result<Embed> {
    Ok(http
        .get("https://soundcloud.com/oembed")
        .timeout(Duration::from_secs(6))
        .query(&[("url", url), ("format", "json")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

fn soundcloud_title(embed: &Embed) -> &str {
    embed
        .author_name
        .as_ref()
        .and_then(|artist| embed.title.strip_suffix(&format!(" by {artist}")))
        .unwrap_or(&embed.title)
}

async fn soundcloud_catalog(
    http: &reqwest::Client,
    link: &Link,
    kind: Kind,
) -> Result<SecondaryCatalog> {
    let mut url = link.url.clone();
    if kind == Kind::Artist {
        let path = format!("{}/tracks", url.path().trim_end_matches('/'));
        url.set_path(&path);
    }
    let output = tokio::time::timeout(
        Duration::from_secs(65),
        tokio::process::Command::new("yt-dlp")
            .args([
                "--ignore-config",
                "--skip-download",
                "--flat-playlist",
                "--dump-single-json",
                "--socket-timeout",
                "10",
                "--extractor-retries",
                "1",
                "--playlist-end",
            ])
            .arg(MAX_SECONDARY_TRACKS.to_string())
            .arg("--")
            .arg(url.as_str())
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("SoundCloud catalog lookup timed out")?
    .context("Run yt-dlp to fetch SoundCloud metadata")?;
    let can_download = output.status.success();
    let mut value: Value = if can_download {
        serde_json::from_slice(&output.stdout)?
    } else if kind == Kind::Song {
        let embed = soundcloud_embed(http, link.url.as_str())
            .await
            .context("SoundCloud could not load this song")?;
        serde_json::json!({ "title": soundcloud_title(&embed), "artist": embed.author_name, "thumbnail": embed.thumbnail_url })
    } else {
        bail!("SoundCloud could not load this catalog.");
    };
    let title = value["title"]
        .as_str()
        .context("SoundCloud did not return a title")?
        .trim_end_matches(" (Tracks)")
        .to_owned();
    let fallback_artist = [
        text(&value["artist"]),
        text(&value["uploader"]),
        if kind == Kind::Artist {
            &title
        } else {
            link.url.path().split('/').nth(1).unwrap_or(&title)
        },
    ]
    .into_iter()
    .find(|s| !s.trim().is_empty())
    .unwrap_or(&title)
    .to_owned();
    let cover = match artwork(text(&value["thumbnail"])) {
        Some(url) => Some(url),
        None => soundcloud_embed(http, link.url.as_str())
            .await
            .ok()
            .and_then(|embed| artwork(embed.thumbnail_url.as_deref().unwrap_or_default())),
    };
    let release = ReleaseMetadata {
        id: text(&value["id"]).into(),
        kind: (kind != Kind::Artist).then(|| {
            if kind == Kind::Album {
                "Album".into()
            } else {
                "Single".into()
            }
        }),
        year: None,
    };
    let mut entries = if kind == Kind::Song {
        vec![value]
    } else {
        value
            .get_mut("entries")
            .and_then(Value::as_array_mut)
            .map(std::mem::take)
            .unwrap_or_default()
    };
    // Flat set entries sometimes contain only a permalink. Read the missing display metadata.
    for batch in entries.chunks_mut(6) {
        let mut requests = tokio::task::JoinSet::new();
        for (index, entry) in batch
            .iter()
            .enumerate()
            .filter(|(_, entry)| text(&entry["title"]).is_empty())
        {
            if let Some(url) = Link::soundcloud_track(text(&entry["url"])) {
                let http = http.clone();
                requests.spawn(async move { (index, soundcloud_embed(&http, &url).await) });
            }
        }
        while let Some(result) = requests.join_next().await {
            if let (index, Ok(embed)) = result? {
                batch[index]["title"] = soundcloud_title(&embed).into();
                batch[index]["artist"] = embed.author_name.unwrap_or_default().into();
            }
        }
    }
    let tracks = entries
        .iter()
        .filter_map(|row| {
            let permalink = [
                text(&row["webpage_url"]),
                text(&row["url"]),
                link.url.as_str(),
            ]
            .into_iter()
            .find_map(Link::soundcloud_track)?;
            let slug = permalink.rsplit('/').next()?.replace('-', " ");
            let artist = [
                text(&row["artist"]),
                text(&row["uploader"]),
                &fallback_artist,
            ]
            .into_iter()
            .find(|name| !name.trim().is_empty())?;
            let title = row["title"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&slug);
            let direct = can_download
                && !matches!(
                    row["availability"].as_str(),
                    Some("private" | "premium_only" | "subscriber_only" | "needs_auth")
                );
            Some(Track {
                video: String::new(),
                soundcloud: direct.then_some(permalink),
                title: title.into(),
                artists: named_credit(artist),
                available: direct,
                duration: row["duration"]
                    .as_f64()
                    .filter(|value| *value > 0.0)
                    .map(|value| value.round() as u64),
            })
        })
        .collect::<Vec<_>>();
    ensure!(
        !tracks.is_empty(),
        "SoundCloud returned no songs for this link."
    );
    Ok(SecondaryCatalog {
        name: title.clone(),
        artwork: cover.clone(),
        artist: kind == Kind::Artist,
        albums: vec![Album {
            release,
            title: if kind == Kind::Artist {
                "SoundCloud tracks".into()
            } else {
                title
            },
            artists: named_credit(&fallback_artist),
            tracks,
            cover: cover.clone(),
            thumbnail: cover,
        }],
    })
}

impl Catalog {
    pub(crate) async fn secondary_catalog(
        &self,
        link: Link,
        providers: &Providers,
        watch: bool,
    ) -> Result<SecondaryCatalog> {
        let link = self.resolve_secondary(link).await?;
        let kind = link
            .kind()
            .context("Paste a Spotify or SoundCloud artist, album, or song link.")?;
        ensure!(
            !watch || matches!(kind, Kind::Artist | Kind::Album),
            "Use an artist or album link to add a watch."
        );
        let mut catalog = if link.provider == Provider::SoundCloud {
            soundcloud_catalog(&self.http, &link, kind).await?
        } else {
            self.spotify_catalog(&link, kind).await?
        };
        // Keep catalog order while matching independent recordings concurrently.
        let mut jobs = Vec::new();
        for (release, album) in catalog.albums.iter().enumerate() {
            let title = if catalog.artist && album.release.kind.is_none() {
                ""
            } else {
                &album.title
            };
            jobs.extend(
                album
                    .tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, track)| !track.available)
                    .map(|(track, item)| (release, track, match_seed(item, title))),
            );
        }
        let mut jobs = jobs.into_iter();
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            while tasks.len() < 6 {
                let Some((release, track, seed)) = jobs.next() else {
                    break;
                };
                let providers = providers.clone();
                tasks.spawn(
                    async move { (release, track, providers.yt_match_secondary(&seed).await) },
                );
            }
            let Some(result) = tasks.join_next().await else {
                break;
            };
            let (release, track, found) = result?;
            if let Ok(Some(song)) = found {
                let album = &mut catalog.albums[release];
                album.tracks[track].video = song.video;
                album.tracks[track].available = true;
            }
        }
        Ok(catalog)
    }

    async fn spotify_catalog(&self, link: &Link, kind: Kind) -> Result<SecondaryCatalog> {
        let entity = self
            .spotify_entity(link.url.path())
            .await
            .context("Spotify did not expose a track list for this link.")?;
        let name = entity["title"]
            .as_str()
            .context("Spotify did not return a title")?
            .to_owned();
        let first = spotify_album(&entity, kind)
            .context("Spotify returned incomplete album information")?;
        let artwork = first.cover.clone();
        let mut albums = vec![first];
        if kind == Kind::Artist {
            let ids = self.spotify_releases(link).await;
            let mut budget = MAX_SECONDARY_TRACKS.saturating_sub(albums[0].tracks.len());
            for id in ids {
                if budget == 0 {
                    break;
                }
                if let Some(entity) = self.spotify_entity(&format!("album/{id}")).await
                    && let Some(mut album) = spotify_album(&entity, Kind::Album)
                {
                    album.tracks.truncate(budget);
                    budget -= album.tracks.len();
                    albums.push(album);
                }
            }
            let titles: HashSet<_> = albums
                .iter()
                .skip(1)
                .flat_map(|album| album.tracks.iter())
                .map(|track| track.title.to_lowercase())
                .collect();
            albums[0]
                .tracks
                .retain(|track| !titles.contains(&track.title.to_lowercase()));
        }
        albums.retain(|album| !album.tracks.is_empty() && !album.artists.is_empty());
        ensure!(
            !albums.is_empty(),
            "Spotify returned no songs for this link."
        );
        Ok(SecondaryCatalog {
            name,
            artwork,
            albums,
            artist: kind == Kind::Artist,
        })
    }

    async fn spotify_releases(&self, link: &Link) -> Vec<String> {
        async {
            let id = link.url.path().trim_matches('/').rsplit('/').next()?;
            let html = self.spotify_page(&format!("artist/{id}")).await?;
            let state = html
                .split_once(r#"<script id="initialState""#)?
                .1
                .split_once('>')?
                .1
                .split_once("</script>")?
                .0;
            let data: Value = serde_json::from_slice(&STANDARD.decode(state.trim()).ok()?).ok()?;
            let discography =
                &data["entities"]["items"][format!("spotify:artist:{id}")]["discography"];
            let mut ids = HashSet::new();
            Some(
                ["albums", "singles"]
                    .into_iter()
                    .flat_map(|key| rows(&discography[key]["items"]))
                    .flat_map(|group| rows(&group["releases"]["items"]))
                    .filter_map(|album| text(&album["uri"]).strip_prefix("spotify:album:"))
                    .filter(|id| {
                        id.len() == 22
                            && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
                            && ids.insert(*id)
                    })
                    .map(str::to_owned)
                    .collect(),
            )
        }
        .await
        .unwrap_or_default()
    }
}

pub(crate) fn match_seed(track: &Track, album: &str) -> Song {
    Song {
        title: track.title.clone(),
        artist: track
            .artists
            .iter()
            .map(|credit| credit.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        album: album.into(),
        duration: track.duration.unwrap_or_default(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_provider_links_to_the_same_kind_of_youtube_music_result() {
        for (url, kind, chosen) in [
            (
                "https://open.spotify.com/intl-gb/artist/0gxyHStUsqpMadRV0Di1Qt?si=share",
                Kind::Artist,
                "https://music.youtube.com/channel/UCabcdefghijkl1234567890",
            ),
            (
                "https://open.spotify.com/album/6eUW0wxWtzkFdaEFsTJto6",
                Kind::Album,
                "https://music.youtube.com/browse/MPREexample",
            ),
            (
                "https://soundcloud.com/artist/sets/collection",
                Kind::Album,
                "https://music.youtube.com/browse/MPREexample",
            ),
            (
                "https://m.soundcloud.com/artist/recording",
                Kind::Song,
                "https://music.youtube.com/watch?v=abcdefghijk",
            ),
        ] {
            let link = Link::parse(url).unwrap();
            assert!(link.kind() == Some(kind));
            assert!(link.accepts_match(chosen, false));
            assert_eq!(link.accepts_match(chosen, true), kind != Kind::Song);
            assert!(!link.accepts_match("https://soundcloud.com/artist", false));
        }
        assert!(
            Link::parse("https://on.soundcloud.com/example")
                .unwrap()
                .is_short()
        );
        assert!(Link::parse("https://open.spotify.com.example/artist/123").is_none());
        assert!(Link::parse("https://soundcloud.com@localhost/artist").is_none());
    }
}
