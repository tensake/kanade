use super::{model::*, now};
use crate::store::Store;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore};
use url::Url;
use ytmusicapi::{SearchFilter, YTMusic};

const DZ: &str = "https://api.deezer.com/";
const LB: &str = "https://api.listenbrainz.org/1/";
const MB: &str = "https://musicbrainz.org/ws/2/";
fn field(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_owned()
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn artwork(v: &Value) -> String {
    rows(&v["thumbnails"])
        .last()
        .map(|r| field(r, "url"))
        .unwrap_or_default()
}
fn valid_mbid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
fn url(base: &str, path: &str, pairs: &[(&str, &str)]) -> Result<Url> {
    let mut u = Url::parse(base)?.join(path)?;
    if !pairs.is_empty() {
        u.query_pairs_mut().extend_pairs(pairs);
    }
    Ok(u)
}
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Artist {
    pub name: String,
    pub image: String,
    pub deezer: u64,
    pub channel: String,
    pub fans: Option<u64>,
}
#[derive(Clone)]
pub struct Providers {
    store: Store,
    http: reqwest::Client,
    slots: Arc<Semaphore>,
    mb_gate: Arc<Mutex<tokio::time::Instant>>,
}
impl Providers {
    pub fn new(store: Store) -> Result<Self> {
        Ok(Self {
            store,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(8))
                .user_agent(concat!(
                    "kanade/",
                    env!("CARGO_PKG_VERSION"),
                    " (https://github.com/tensake/kanade)"
                ))
                .build()?,
            slots: Arc::new(Semaphore::new(3)),
            mb_gate: Arc::new(Mutex::new(tokio::time::Instant::now())),
        })
    }
    async fn cached<F: Future<Output = Result<Value>>>(
        &self,
        key: String,
        ttl: i64,
        fetch: F,
    ) -> Result<Value> {
        let old = self.store.rec_cached::<Value>(key.clone()).await?;
        if let Some((at, v)) = &old
            && now() - at < ttl
        {
            return Ok(v.clone());
        }
        let _permit = self.slots.acquire().await?;
        match tokio::time::timeout(Duration::from_secs(35), fetch).await {
            Ok(Ok(v)) => {
                self.store.rec_cache(key, &v).await?;
                Ok(v)
            }
            _ => old
                .map(|(_, v)| v)
                .context("Recommendation provider unavailable"),
        }
    }
    async fn request(&self, u: Url, body: Option<&Value>) -> Result<Value> {
        for attempt in 0..3 {
            if u.host_str() == Some("musicbrainz.org") {
                let mut gate = self.mb_gate.lock().await;
                tokio::time::sleep_until(*gate).await;
                *gate = tokio::time::Instant::now() + Duration::from_millis(1100);
            }
            let req = if let Some(body) = body {
                self.http.post(u.clone()).json(body)
            } else {
                self.http.get(u.clone())
            };
            if let Ok(resp) = req.send().await {
                let status = resp.status();
                if status.is_success() {
                    let v: Value = resp.json().await?;
                    if v.get("error").is_none() {
                        return Ok(v);
                    }
                    if v.pointer("/error/code").and_then(Value::as_i64) != Some(4) {
                        bail!("Provider rejected lookup")
                    }
                } else if status.as_u16() != 429 && !status.is_server_error() {
                    bail!("Provider returned {status}")
                } else if let Some(wait) = resp
                    .headers()
                    .get("retry-after")
                    .or_else(|| resp.headers().get("x-ratelimit-reset-in"))
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    ensure!(wait <= 8, "Provider rate limited");
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(300 << attempt)).await;
        }
        bail!("Provider temporarily unavailable")
    }
    async fn get(&self, base: &str, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        let u = url(base, path, params)?;
        self.cached(u.to_string(), 7 * DAY, self.request(u, None))
            .await
    }
    async fn dz_artist(&self, s: &Song) -> Result<Option<u64>> {
        if s.deezer_artist > 0 {
            return Ok(Some(s.deezer_artist));
        }
        if !s.title.is_empty() {
            let query = format!("artist:\"{}\" track:\"{}\"", s.artist, s.title);
            let v = self
                .get(DZ, "search/track", &[("q", &query), ("limit", "20")])
                .await?;
            let ids: BTreeSet<_> = rows(&v["data"])
                .iter()
                .filter(|v| dz_song(v).is_some_and(|t| t.matches(s)))
                .filter_map(|v| v["artist"]["id"].as_u64())
                .collect();
            if ids.len() > 1 {
                return Ok(None);
            }
            if ids.len() == 1 {
                return Ok(ids.first().copied());
            }
        }
        let v = self
            .get(DZ, "search/artist", &[("q", &s.artist), ("limit", "50")])
            .await?;
        let ids: Vec<_> = rows(&v["data"])
            .iter()
            .filter(|v| norm(&field(v, "name")) == norm(&s.artist))
            .filter_map(|v| v["id"].as_u64())
            .collect();
        Ok((ids.len() == 1).then(|| ids[0]))
    }
    pub async fn related(&self, c: &Config, s: &Song, channel: &str, dz: u64) -> Vec<Artist> {
        let mut out = vec![];
        if c.deezer {
            let id = if dz > 0 {
                Some(dz)
            } else {
                self.dz_artist(s).await.ok().flatten()
            };
            if let Some(id) = id
                && let Ok(v) = self
                    .get(DZ, &format!("artist/{id}/related"), &[("limit", "12")])
                    .await
            {
                out.extend(rows(&v["data"]).iter().filter_map(|v| {
                    Some(Artist {
                        name: field(v, "name"),
                        image: field(v, "picture_medium"),
                        deezer: v["id"].as_u64()?,
                        fans: v["nb_fan"].as_u64(),
                        ..Default::default()
                    })
                }))
            }
        }
        let inferred = if c.youtube && channel.is_empty() && !s.title.is_empty() {
            self.yt_match(s)
                .await
                .ok()
                .flatten()
                .map(|s| s.channel)
                .unwrap_or_default()
        } else {
            String::new()
        };
        let channel = if channel.is_empty() {
            &inferred
        } else {
            channel
        };
        if c.youtube && crate::catalog::source::channel(channel) {
            let v = self
                .cached(format!("yt:artist:{channel}"), 7 * DAY, async {
                    crate::catalog::Catalog::new()?
                        .related_artists(channel)
                        .await
                })
                .await;
            if let Ok(v) = v {
                let youtube = rows(&v);
                if !youtube.is_empty() {
                    out.truncate(8);
                }
                for a in youtube.iter().take(12) {
                    if out.len() >= 12 {
                        break;
                    }
                    let channel = field(a, "browseId");
                    if crate::catalog::source::channel(&channel) {
                        let name = field(a, "title");
                        let duplicates: Vec<_> = out
                            .iter()
                            .enumerate()
                            .filter(|(_, artist)| norm(&artist.name) == norm(&name))
                            .map(|(i, artist)| (i, artist.deezer))
                            .collect();
                        let mut merged = false;
                        for (i, dz) in duplicates {
                            if dz > 0
                                && let Ok(Some(seed)) = self.artist_seed(dz).await
                                && let Ok(Some(hit)) = self.yt_match(&seed).await
                                && hit.channel == channel
                            {
                                out[i].channel = channel.clone();
                                merged = true;
                                break;
                            }
                        }
                        if merged {
                            continue;
                        }
                        out.push(Artist {
                            name,
                            image: artwork(a),
                            channel,
                            ..Default::default()
                        })
                    }
                }
            }
        }
        out.truncate(12);
        out
    }
    pub async fn deezer_album(&self, id: u64) -> Result<(String, String, Vec<Song>)> {
        let path = format!("album/{id}");
        let album = self.get(DZ, &path, &[]).await?;
        let title = field(&album, "title");
        let cover = field(&album, "cover_medium");
        ensure!(!title.is_empty(), "Deezer omitted the album title");
        let page_size = 100;
        let tracks_path = format!("{path}/tracks");
        let mut tracks = Vec::new();
        for page in 0..100 {
            let offset = (page * page_size).to_string();
            let value = self
                .get(DZ, &tracks_path, &[("index", &offset), ("limit", "100")])
                .await?;
            tracks.extend(
                rows(&value["data"])
                    .iter()
                    .filter_map(dz_song)
                    .map(|mut song| {
                        song.album.clone_from(&title);
                        song.art.clone_from(&cover);
                        song.deezer_album = id;
                        song
                    }),
            );
            if value["next"].as_str().is_none() {
                break;
            }
        }
        Ok((title, cover, tracks))
    }

    pub async fn deezer_album_for_track(&self, track: u64) -> Result<Option<u64>> {
        let result = self.get(DZ, &format!("track/{track}"), &[]).await?;
        Ok(result["album"]["id"].as_u64())
    }

    pub async fn yt_match(&self, s: &Song) -> Result<Option<Song>> {
        Ok(self.yt_matches(s).await?.into_iter().next())
    }
    pub(crate) async fn yt_match_secondary(&self, song: &Song) -> Result<Option<Song>> {
        Ok(self.yt_candidates(song, true).await?.into_iter().next())
    }

    pub(super) async fn yt_matches(&self, song: &Song) -> Result<Vec<Song>> {
        self.yt_candidates(song, false).await
    }

    async fn yt_candidates(&self, song: &Song, secondary: bool) -> Result<Vec<Song>> {
        let query = format!("{} {}", song.artist, song.title);
        let simplified = format!(
            "{} {}",
            song.artist,
            super::matching::query_title(&song.title)
        );
        let mut searched = false;
        let mut candidates = Vec::new();
        for (filter, query) in [
            (SearchFilter::Songs, &query),
            (SearchFilter::Songs, &simplified),
            (SearchFilter::Videos, &simplified),
        ]
        .into_iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            (index != 1 || !query.eq_ignore_ascii_case(&simplified)).then_some(entry)
        }) {
            let result = self
                .cached(format!("yt:recording-v2:{filter:?}:{query}"), DAY, async {
                    Ok(Value::Array(
                        YTMusic::new()?
                            .search(query, Some(filter), None, 16, false)
                            .await?,
                    ))
                })
                .await;
            if let Ok(result) = result {
                searched = true;
                let results: Vec<_> = rows(&result).iter().filter_map(yt_song).collect();
                let matches = super::matching::youtube_matches(song, results.clone());
                if !matches.is_empty() {
                    return Ok(matches);
                }
                candidates.extend(results);
            }
        }
        if valid_mbid(&song.artist_mbid)
            && let Ok(artist) = self
                .get(
                    MB,
                    &format!("artist/{}", song.artist_mbid),
                    &[("fmt", "json"), ("inc", "aliases")],
                )
                .await
            && field(&artist, "id") == song.artist_mbid
        {
            let mut canonical = song.clone();
            canonical.artist = field(&artist, "name");
            let matches = super::matching::youtube_matches(&canonical, candidates.clone());
            if !matches.is_empty() {
                return Ok(matches);
            }
        }
        if !song.album.is_empty()
            && !song.artist.is_empty()
            && let Ok(matches) = self.yt_release_matches(song).await
            && !matches.is_empty()
        {
            return Ok(matches);
        }
        ensure!(searched, "YouTube Music search failed");
        if secondary && song.duration == 0 {
            return Ok(super::matching::unique_recording(song, candidates)
                .into_iter()
                .collect());
        }
        Ok(Vec::new())
    }

    async fn yt_release_matches(&self, song: &Song) -> Result<Vec<Song>> {
        let query = format!("{} {}", song.artist, song.album);
        let albums = self
            .cached(format!("yt:recording-release:{query}"), DAY, async {
                Ok(Value::Array(
                    YTMusic::new()?
                        .search(&query, Some(SearchFilter::Albums), None, 12, false)
                        .await?,
                ))
            })
            .await?;
        let mut tracks = Vec::new();
        for id in rows(&albums)
            .iter()
            .filter(|album| {
                norm(&field(album, "title")) == norm(&song.album)
                    && rows(&album["artists"])
                        .iter()
                        .any(|artist| norm(&field(artist, "name")) == norm(&song.artist))
            })
            .filter_map(|album| album["browseId"].as_str())
            .filter(|id| crate::catalog::source::album(id))
            .take(2)
        {
            let release = self
                .cached(format!("yt:recording-release-id:{id}"), DAY, async {
                    Ok(Value::Object(YTMusic::new()?.get_album(id).await?))
                })
                .await?;
            tracks.extend(
                rows(&release["tracks"])
                    .iter()
                    .filter_map(yt_song)
                    .map(|mut track| {
                        track.album = field(&release, "title");
                        track
                    }),
            );
        }
        Ok(super::matching::youtube_matches(song, tracks))
    }
    pub async fn artist_seed(&self, id: u64) -> Result<Option<Song>> {
        let v = self
            .get(DZ, &format!("artist/{id}/top"), &[("limit", "1")])
            .await?;
        Ok(rows(&v["data"])
            .iter()
            .filter_map(dz_song)
            .find(|s| s.deezer_artist == id))
    }
    async fn yt_radio(&self, s: &Song, deep: bool) -> Result<Vec<Song>> {
        let seed = if !s.video.is_empty() {
            s.clone()
        } else {
            let Some(hit) = self.yt_match(s).await? else {
                return Ok(vec![]);
            };
            hit
        };
        let id = seed.video;
        let v = self
            .cached(format!("yt:radio:{id}"), 7 * DAY, async {
                Ok(Value::Object(
                    YTMusic::new()?
                        .get_watch_playlist(Some(&id), None, 30, true, false)
                        .await?,
                ))
            })
            .await?;
        let mut songs: Vec<_> = rows(&v["tracks"])
            .iter()
            .filter_map(yt_song)
            .filter(|t| t.video != id && !t.matches(s))
            .collect();
        if deep && crate::catalog::source::album(&seed.yt_album) {
            let album_id = seed.yt_album;
            if let Ok(v) = self
                .cached(format!("yt:album:{album_id}"), 14 * DAY, async {
                    let album = crate::catalog::Catalog::new()?
                        .album(&album_id, None)
                        .await?;
                    Ok(serde_json::to_value(album)?)
                })
                .await
            {
                let album: crate::catalog::Album = serde_json::from_value(v)?;
                for track in album
                    .tracks
                    .into_iter()
                    .filter(|t| t.available && t.video != id)
                {
                    let credits = if track.artists.is_empty() {
                        &album.artists
                    } else {
                        &track.artists
                    };
                    let candidate = Song {
                        title: track.title,
                        artist: credits
                            .iter()
                            .map(|a| a.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        album: album.title.clone(),
                        duration: track.duration.unwrap_or_default(),
                        video: track.video,
                        channel: credits
                            .first()
                            .and_then(|a| a.id.clone())
                            .unwrap_or_default(),
                        art: album
                            .thumbnail
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_default(),
                        reasons: [format!(
                            "From {}, an album by {}.",
                            album.title, seed.artist
                        )]
                        .into(),
                        ..Default::default()
                    };
                    if !candidate.matches(s) {
                        songs.push(candidate)
                    }
                }
            }
        }
        Ok(songs)
    }
    async fn dz_tracks(&self, s: &Song, deep: bool) -> Result<Vec<Song>> {
        let Some(id) = self.dz_artist(s).await? else {
            return Ok(vec![]);
        };
        let mut artists = vec![(id, None)];
        if let Ok(v) = self
            .get(DZ, &format!("artist/{id}/related"), &[("limit", "4")])
            .await
        {
            artists.extend(
                rows(&v["data"])
                    .iter()
                    .filter_map(|a| Some((a["id"].as_u64()?, a["nb_fan"].as_u64()))),
            )
        }
        let mut songs = vec![];
        let mut top_available = false;
        for (artist, fans) in artists {
            if let Ok(v) = self
                .get(DZ, &format!("artist/{artist}/top"), &[("limit", "30")])
                .await
            {
                top_available = true;
                for mut t in rows(&v["data"]).iter().filter_map(dz_song) {
                    t.fans = fans;
                    songs.push(t)
                }
            }
            if deep
                && let Ok(v) = self
                    .get(DZ, &format!("artist/{artist}/albums"), &[("limit", "5")])
                    .await
                && let Some(album) = rows(&v["data"])
                    .iter()
                    .find(|a| a["record_type"] == "album")
                && let Some(id) = album["id"].as_u64()
                && let Ok(v) = self.get(DZ, &format!("album/{id}/tracks"), &[]).await
            {
                for r in rows(&v["data"]) {
                    if let Some(mut t) = dz_song(r) {
                        t.album = field(album, "title");
                        t.art = field(album, "cover_medium");
                        t.fans = fans;
                        songs.push(t)
                    }
                }
            }
        }
        ensure!(
            top_available || !songs.is_empty(),
            "Deezer catalogue unavailable"
        );
        Ok(songs)
    }
    async fn lb_radio(&self, s: &Song, gems: bool, resolve: bool) -> Result<Vec<Song>> {
        let mut id = s.artist_mbid.clone();
        if !valid_mbid(&id) && resolve {
            let q = format!("artist:\"{}\"", s.artist.replace('"', ""));
            let v = self
                .get(
                    MB,
                    "artist",
                    &[("query", &q), ("fmt", "json"), ("limit", "10")],
                )
                .await?;
            let mut exact = rows(&v["artists"])
                .iter()
                .filter(|a| norm(&field(a, "name")) == norm(&s.artist));
            if let Some(a) = exact.next()
                && exact.next().is_none()
            {
                id = field(a, "id")
            }
        }
        if !valid_mbid(&id) {
            return Ok(vec![]);
        }
        let radio = self
            .get(
                LB,
                &format!("lb-radio/artist/{id}"),
                &[
                    ("mode", if gems { "hard" } else { "medium" }),
                    ("max_similar_artists", "8"),
                    ("max_recordings_per_artist", "4"),
                    ("pop_begin", if gems { "10" } else { "0" }),
                    ("pop_end", if gems { "60" } else { "100" }),
                ],
            )
            .await?;
        let picks = radio
            .as_object()
            .context("Invalid artist radio response")?
            .values()
            .flat_map(rows)
            .filter(|r| valid_mbid(&field(r, "recording_mbid")))
            .take(40)
            .collect::<Vec<_>>();
        let ids = picks
            .iter()
            .map(|r| field(r, "recording_mbid"))
            .collect::<Vec<_>>()
            .join(",");
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let meta = self
            .get(
                LB,
                "metadata/recording/",
                &[("recording_mbids", &ids), ("inc", "artist release tag")],
            )
            .await
            .unwrap_or(Value::Null);
        let mut out = vec![];
        let mut fallbacks = 4;
        for r in picks {
            let mbid = field(r, "recording_mbid");
            let data = &meta[&mbid];
            let rec = &data["recording"];
            let title = field(rec, "name");
            if !title.is_empty() {
                let release = &data["release"];
                let art = field(release, "caa_release_mbid");
                out.push(Song {
                    title,
                    artist: field(&data["artist"], "name"),
                    total_listens: r["total_listen_count"].as_u64(),
                    artist_mbid: field(r, "similar_artist_mbid"),
                    album: field(release, "name"),
                    isrc: rec["isrcs"][0].as_str().unwrap_or_default().into(),
                    mbid,
                    duration: rec["length"].as_u64().unwrap_or_default() / 1000,
                    genre: field(&data["tag"]["recording"][0], "tag"),
                    art: if valid_mbid(&art) {
                        format!("https://coverartarchive.org/release/{art}/front-250")
                    } else {
                        String::new()
                    },
                    ..Default::default()
                });
                continue;
            }
            if fallbacks == 0 {
                continue;
            }
            fallbacks -= 1;
            if !resolve || !valid_mbid(&mbid) {
                continue;
            }
            if let Ok(v) = self
                .get(
                    MB,
                    &format!("recording/{mbid}"),
                    &[("fmt", "json"), ("inc", "artist-credits+isrcs+releases")],
                )
                .await
            {
                let title = field(&v, "title");
                if !title.is_empty() {
                    out.push(Song {
                        title,
                        artist: field(r, "similar_artist_name"),
                        total_listens: r["total_listen_count"].as_u64(),
                        artist_mbid: field(r, "similar_artist_mbid"),
                        mbid,
                        isrc: v["isrcs"][0].as_str().unwrap_or_default().into(),
                        album: field(&v["releases"][0], "title"),
                        duration: v["length"].as_u64().unwrap_or_default() / 1000,
                        ..Default::default()
                    })
                }
            }
        }
        Ok(out)
    }
    pub async fn library_popularity(&self, songs: &mut [Song]) -> Result<()> {
        let cached = self.store.popularity_cache("dz:pop:").await?;
        let mut remaining = 12;
        for s in songs
            .iter_mut()
            .filter(|s| s.owned() && !s.artist.is_empty())
        {
            let key = format!(
                "dz:pop:{}",
                serde_json::to_string(&(&s.artist, &s.title, &s.album, s.duration))?
            );
            if let Some((at, rank)) = cached.get(&key) {
                s.rank = s.rank.or(*rank);
                if now() - at < 30 * DAY {
                    continue;
                }
            }
            if remaining == 0 {
                continue;
            }
            remaining -= 1;
            let q = format!("artist:\"{}\" track:\"{}\"", s.artist, s.title);
            let value = self
                .get(DZ, "search/track", &[("q", &q), ("limit", "20")])
                .await?;
            let rank = rows(&value["data"])
                .iter()
                .filter_map(dz_song)
                .find(|v| s.matches(v))
                .and_then(|v| v.rank);
            self.store.rec_cache(key, &rank).await?;
            s.rank = s.rank.or(rank);
        }
        Ok(())
    }
    pub async fn popularity(&self, songs: &mut [Song]) -> Result<()> {
        let cached = self.store.popularity_cache("lb:pop:").await?;
        let mut missing = vec![];
        for s in songs.iter_mut().filter(|s| valid_mbid(&s.mbid)) {
            if let Some((at, value)) = cached.get(&format!("lb:pop:{}", s.mbid)) {
                s.listeners = *value;
                if now() - at < 30 * DAY {
                    continue;
                }
            }
            if missing.len() < 100 {
                missing.push(s.mbid.clone());
            }
        }
        if !missing.is_empty() {
            let v = self
                .request(
                    url(LB, "popularity/recording", &[])?,
                    Some(&json!({"recording_mbids":missing})),
                )
                .await?;
            let mut values = std::collections::HashMap::new();
            for r in rows(&v) {
                let id = field(r, "recording_mbid");
                let value = r["total_user_count"].as_u64();
                self.store.rec_cache(format!("lb:pop:{id}"), &value).await?;
                values.insert(id, value);
            }
            for s in songs {
                if let Some(value) = values.get(&s.mbid) {
                    s.listeners = *value
                }
            }
        }
        Ok(())
    }
    pub async fn sync_history(&self, owner: &str, user: &str) -> Result<()> {
        self.sync_from(LB, owner, user).await
    }
    async fn sync_from(&self, base: &str, owner: &str, user: &str) -> Result<()> {
        if user.is_empty() {
            return Ok(());
        }
        let source = format!("lb:{user}");
        let cursor = format!("listen-cursor:{}", serde_json::to_string(&(owner, user))?);
        let until = now();
        let last = self
            .store
            .rec_cached::<i64>(cursor.clone())
            .await?
            .map(|(_, v)| v);
        let floor = last.map_or(until - 14 * DAY, |at| at - 3600);
        let mut end = until + 1;
        let mut first = true;
        let mut events = vec![];
        loop {
            let mut u = url(base, "user/", &[])?;
            u.path_segments_mut()
                .unwrap()
                .pop_if_empty()
                .push(user)
                .push("listens");
            u.query_pairs_mut().append_pair("count", "1000");
            if first {
                u.query_pairs_mut()
                    .append_pair("min_ts", &floor.to_string());
                first = false;
            } else {
                u.query_pairs_mut().append_pair("max_ts", &end.to_string());
            }
            let v = self.request(u, None).await?;
            let page = v
                .pointer("/payload/listens")
                .and_then(Value::as_array)
                .context("Invalid listen history")?;
            for e in page {
                if let Some((at, s)) = listen(e)
                    && at > floor
                    && at <= until
                {
                    events.push((at, s))
                }
            }
            self.store
                .rec_append(owner.into(), source.clone(), std::mem::take(&mut events))
                .await?;
            let oldest = page
                .last()
                .and_then(|e| e["listened_at"].as_i64())
                .unwrap_or(0);
            if page.len() < 1000 || oldest <= floor {
                break;
            }
            ensure!(oldest < end, "Invalid listen history cursor");
            end = oldest;
        }
        self.store.rec_cache(cursor, &until).await
    }
}
pub fn listen(e: &Value) -> Option<(i64, Song)> {
    let m = &e["track_metadata"];
    let s = Song {
        title: field(m, "track_name"),
        artist: field(m, "artist_name"),
        album: field(m, "release_name"),
        mbid: m
            .pointer("/mbid_mapping/recording_mbid")
            .or_else(|| m.pointer("/additional_info/recording_mbid"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        artist_mbid: m
            .pointer("/mbid_mapping/artist_mbids/0")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        duration: m["additional_info"]["duration_ms"]
            .as_u64()
            .unwrap_or_default()
            / 1000,
        ..Default::default()
    };
    (!s.title.is_empty() && !s.artist.is_empty()).then_some((e["listened_at"].as_i64()?, s))
}
fn dz_song(v: &Value) -> Option<Song> {
    let t = Song {
        deezer_artist: v["artist"]["id"].as_u64().unwrap_or_default(),
        deezer_album: v["album"]["id"].as_u64().unwrap_or_default(),
        deezer: v["id"].as_u64()?.to_string(),
        artist: field(&v["artist"], "name"),
        title: field(v, "title"),
        album: field(&v["album"], "title"),
        art: field(&v["album"], "cover_medium"),
        rank: v["rank"].as_u64(),
        duration: v["duration"].as_u64().unwrap_or_default(),
        isrc: field(v, "isrc"),
        ..Default::default()
    };
    (!t.title.is_empty() && !t.artist.is_empty()).then_some(t)
}
fn yt_song(v: &Value) -> Option<Song> {
    let video = field(v, "videoId");
    let artist = rows(&v["artists"])
        .iter()
        .map(|a| field(a, "name"))
        .collect::<Vec<_>>()
        .join(", ");
    let title = field(v, "title");
    if !crate::catalog::source::video(&video)
        || artist.is_empty()
        || title.is_empty()
        || v["isAvailable"].as_bool() == Some(false)
    {
        return None;
    }
    Some(Song {
        video,
        yt_album: field(&v["album"], "id"),
        channel: field(&v["artists"][0], "id"),
        artist,
        title,
        album: field(&v["album"], "name"),
        duration: v["duration_seconds"]
            .as_u64()
            .or_else(|| v["duration_seconds"].as_str()?.parse().ok())
            .or_else(|| v["lengthSeconds"].as_u64())
            .or_else(|| v["lengthSeconds"].as_str()?.parse().ok())
            .or_else(|| {
                v["length"]
                    .as_str()
                    .or_else(|| v["duration"].as_str())?
                    .split(':')
                    .try_fold(0u64, |n, x| {
                        n.checked_mul(60)?.checked_add(x.parse::<u64>().ok()?)
                    })
            })
            .unwrap_or(0),
        art: artwork(v),
        ..Default::default()
    })
}

pub trait CandidateProvider {
    fn name(&self) -> &'static str;
    async fn candidates(
        &self,
        api: &Providers,
        seed: &Song,
        k: Kind,
        c: &Config,
    ) -> Result<Vec<Song>>;
}
pub enum Source {
    Deezer,
    YouTube,
    ListenBrainz,
}
impl Source {
    pub fn enabled(config: &Config) -> impl Iterator<Item = Source> {
        [
            (config.deezer, Self::Deezer),
            (config.youtube, Self::YouTube),
            (config.listenbrainz, Self::ListenBrainz),
        ]
        .into_iter()
        .filter_map(|(enabled, p)| enabled.then_some(p))
    }
    pub fn reason(&self, seed: &Song) -> String {
        match self {
            Self::YouTube => format!("Song radio for {} by {}.", seed.title, seed.artist),
            _ => format!(
                "Suggested from {}’s artist radio or catalogue.",
                seed.artist
            ),
        }
    }
}
impl CandidateProvider for Source {
    fn name(&self) -> &'static str {
        match self {
            Self::Deezer => "Deezer",
            Self::YouTube => "YouTube Music",
            Self::ListenBrainz => "ListenBrainz",
        }
    }
    async fn candidates(
        &self,
        api: &Providers,
        s: &Song,
        k: Kind,
        c: &Config,
    ) -> Result<Vec<Song>> {
        match self {
            Self::Deezer => api.dz_tracks(s, k == Kind::Gems).await,
            Self::YouTube => api.yt_radio(s, k == Kind::Gems).await,
            Self::ListenBrainz => api.lb_radio(s, k == Kind::Gems, c.musicbrainz).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[test]
    fn normalizes_tracks_without_inventing_popularity() {
        let dz = json!({"id":42,"title":"Été","artist":{"id":3,"name":"A"},"album":{"title":"B"},"duration":128});
        let yt = json!({"videoId":"abcdefghijk","title":"Été","artists":[{"name":"A","id":"channel"}],"length":"2:08","album":{"name":"B"}});
        let a = dz_song(&dz).unwrap();
        let b = yt_song(&yt).unwrap();
        assert!(a.matches(&b));
        assert_eq!(a.rank, None);
        assert_eq!(b.duration, 128);
        assert!(dz_song(&Value::Null).is_none());
    }
    #[tokio::test]
    async fn sync_replays_overlap_without_duplicating_listens() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path()).await?;
        let api = Providers::new(db.clone())?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/", listener.local_addr()?);
        let at = now() - 10;
        let since = Arc::new(std::sync::Mutex::new(vec![]));
        let captured = since.clone();
        let routes=Router::new().route("/user/test/listens",get(move |axum::extract::Query(q):axum::extract::Query<std::collections::HashMap<String,i64>>| {
            captured.lock().unwrap().push(q["min_ts"]);
            async move{Json(json!({"payload":{"listens":[{"listened_at":at,"track_metadata":{"track_name":"Track","artist_name":"Artist","release_name":"Album"}}]}}))}
        }));
        let task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        api.sync_from(&base, "owner", "test").await?;
        api.sync_from(&base, "owner", "test").await?;
        let listens = db.rec_listens("owner".into(), "lb:test".into()).await?;
        assert_eq!(listens.len(), 1);
        assert_eq!(listens[0].0, at);
        let calls = since.lock().unwrap();
        assert!(calls[1] > calls[0]);
        task.abort();
        Ok(())
    }
    #[tokio::test]
    async fn rate_limit_retries_and_stale_cache_survives_outage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path()).await?;
        let p = Providers::new(db.clone())?;
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let u = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let api = Router::new().route(
            "/",
            get(move || {
                let seen = seen.clone();
                async move {
                    if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                        (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")]).into_response()
                    } else {
                        Json(json!({"data":[]})).into_response()
                    }
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        let empty = p.cached("test".into(), DAY, p.request(u, None)).await?;
        assert_eq!(count.load(Ordering::SeqCst), 2);
        task.abort();
        let stale = p
            .cached("test".into(), 0, async { bail!("unavailable") })
            .await?;
        assert_eq!(empty, stale);
        assert!(
            p.cached("uncached".into(), 0, async { bail!("unavailable") })
                .await
                .is_err()
        );
        Ok(())
    }
}
