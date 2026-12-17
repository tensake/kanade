use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use ytmusicapi::{
    JsonDict, YTMusic,
    helpers::initialize_context,
    parsers::{
        albums::parse_album_header_2024, library::parse_albums, playlists::parse_playlist_items,
    },
};

mod lyrics;
mod metrics;
pub(crate) mod secondary;
mod sidecars;
pub(crate) mod source;

pub(crate) use lyrics::Lyrics;
pub(crate) use metrics::ArtistMetrics;

use source::Source;

pub struct Catalog {
    api: YTMusic,
    http: reqwest::Client,
    lrclib_after: Option<std::time::Instant>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Credit {
    pub name: String,
    pub id: Option<String>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Track {
    pub video: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soundcloud: Option<String>,
    pub title: String,
    pub artists: Vec<Credit>,
    pub available: bool,
    pub duration: Option<u64>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Album {
    #[serde(default)]
    pub release: ReleaseMetadata,
    pub title: String,
    pub artists: Vec<Credit>,
    pub tracks: Vec<Track>,
    pub cover: Option<url::Url>,
    pub thumbnail: Option<url::Url>,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ReleaseMetadata {
    pub id: String,
    pub kind: Option<String>,
    pub year: Option<u16>,
}

pub struct Selection {
    pub owner: Option<String>,
    pub name: Option<String>,
    pub artwork: Option<url::Url>,
    pub releases: BTreeMap<String, Release>,
    pub playlist: Option<String>,
    pub top_songs: BTreeMap<String, usize>,
}

#[derive(Default)]
pub struct Release {
    pub full: bool,
    pub(crate) short_release: bool,
    pub songs: BTreeMap<String, String>,
}

impl Release {
    pub fn fill_release_type(&self, album: &mut Album) {
        if album.release.kind.is_none() && self.short_release {
            album.release.kind = Some(
                if album.tracks.len() == 1 {
                    "Single"
                } else {
                    "EP"
                }
                .into(),
            );
        }
    }

    pub fn profile_song<'a>(&'a self, track: &Track, album: &Album) -> Option<&'a str> {
        if let Some((video, _)) = self.songs.get_key_value(&track.video) {
            return Some(video);
        }
        if album
            .tracks
            .iter()
            .filter(|item| item.title == track.title)
            .count()
            != 1
        {
            return None;
        }
        // Top songs and the official release can link different videos for a track.
        // Match the exact title on this release, then let the importer verify the artist.
        let mut matches = self.songs.iter().filter(|(video, title)| {
            *title == &track.title && !album.tracks.iter().any(|item| &item.video == *video)
        });
        let (video, _) = matches.next()?;
        matches.next().is_none().then_some(video.as_str())
    }
}

const SINGLE_COLUMN: &str = "/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents";
const TWO_COLUMN: &str = "/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents";
const ARTIST_HEADER: &str = "/header/musicImmersiveHeaderRenderer";
const PAGE_TYPE: &str =
    "/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType";

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

pub fn credited(artists: &[Credit], owner: &str) -> bool {
    artists
        .iter()
        .any(|credit| credit.id.as_deref() == Some(owner))
}

fn credits(value: &Value) -> Vec<Credit> {
    rows(value)
        .iter()
        .filter_map(|value| {
            let name = value["name"].as_str()?.trim();
            (!name.is_empty()).then(|| Credit {
                name: name.into(),
                id: value["id"].as_str().map(str::to_owned),
            })
        })
        .collect()
}

fn share_artist_id(header: &Value) -> Option<String> {
    let encoded = header
        .pointer("/shareEndpoint/shareEntityEndpoint/serializedShareEntity")?
        .as_str()?;
    // The canonical Artist Share link stores its channel ID as a protobuf field.
    // Decode only that exact field shape. The subscription channel may be different.
    let decoded = percent_decode_str(encoded).decode_utf8().ok()?;
    let bytes = STANDARD.decode(decoded.as_bytes()).ok()?;
    let [0x1a, 24, id @ ..] = bytes.as_slice() else {
        return None;
    };
    let id = std::str::from_utf8(id).ok()?.to_owned();
    source::channel(&id).then_some(id)
}

fn canonical_artist(header: &Value, id: &str) -> String {
    share_artist_id(header).unwrap_or_else(|| id.into())
}

fn add_profile_songs(releases: &mut BTreeMap<String, Release>, songs: &[Value], owner: &str) {
    for song in songs {
        let id = text(&song["album"]["id"]);
        let video = text(&song["videoId"]);
        let title = text(&song["title"]);
        if source::album(id)
            && source::video(video)
            && !title.trim().is_empty()
            && credited(&credits(&song["artists"]), owner)
        {
            releases
                .entry(id.into())
                .or_default()
                .songs
                .insert(video.into(), title.into());
        }
    }
}

fn release_shelves(
    sections: &[Value],
) -> impl Iterator<Item = (bool, &Value, Option<&Vec<Value>>)> {
    sections.iter().filter_map(|section| {
        let shelf = section.get("musicCarouselShelfRenderer")?;
        let title = shelf.pointer("/header/musicCarouselShelfBasicHeaderRenderer/title/runs/0")?;
        let short = match text(&title["text"]).trim().to_ascii_lowercase().as_str() {
            "albums" => false,
            "singles" | "eps" | "singles & eps" | "singles and eps" => true,
            _ => return None,
        };
        let endpoint = &title["navigationEndpoint"]["browseEndpoint"];
        Some((short, endpoint, shelf["contents"].as_array()))
    })
}

fn object(value: Value) -> JsonDict {
    match value {
        Value::Object(value) => value,
        _ => unreachable!("request body is a JSON object"),
    }
}

fn release_metadata(response: &Value) -> ReleaseMetadata {
    let header = response
        .pointer(TWO_COLUMN)
        .or_else(|| response.pointer(SINGLE_COLUMN))
        .into_iter()
        .flat_map(rows)
        .find_map(|section| section.get("musicResponsiveHeaderRenderer"));
    let Some(header) = header else {
        return ReleaseMetadata::default();
    };
    let kind = header
        .pointer("/subtitle/runs/0/text")
        .and_then(Value::as_str)
        .filter(|kind| !kind.trim().is_empty())
        .map(str::to_owned);
    let year = rows(&header["subtitle"]["runs"])
        .iter()
        .filter_map(|run| run["text"].as_str()?.trim().parse::<u16>().ok())
        .find(|year| (1900..=2999).contains(year));
    ReleaseMetadata {
        kind,
        year,
        ..ReleaseMetadata::default()
    }
}

fn parse_album(response: Value) -> Result<(Album, Option<String>)> {
    const TRACKS: &str = "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents/0/musicShelfRenderer/contents";
    let tracks = response
        .pointer(TRACKS)
        .and_then(Value::as_array)
        .context("YouTube Music album has no track list")?;
    let meta = parse_album_header_2024(response.as_object().context("Invalid album metadata")?);
    let title = meta
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .context("YouTube Music album has no title")?;
    let artists = meta.get("artists").map(credits).unwrap_or_default();
    let tracks = parse_playlist_items(tracks, true, false)
        .into_iter()
        .map(|row| Track {
            soundcloud: None,
            video: text(&row["videoId"]).into(),
            title: text(&row["title"]).into(),
            artists: credits(&row["artists"]),
            available: row["isAvailable"].as_bool() != Some(false),
            duration: row["duration_seconds"].as_u64(),
        })
        .collect();
    let playlist = meta
        .get("audioPlaylistId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok((
        Album {
            release: release_metadata(&response),
            title: title.into(),
            artists,
            tracks,
            cover: meta.get("thumbnails").and_then(sidecars::album_cover_url),
            thumbnail: meta
                .get("thumbnails")
                .and_then(sidecars::album_thumbnail_url),
        },
        playlist,
    ))
}

impl Catalog {
    pub fn new() -> Result<Self> {
        Ok(Self {
            api: YTMusic::new()?,
            lrclib_after: None,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }

    async fn browse(&self, body: Value) -> Result<Value> {
        self.api
            .debug_send_request("browse", object(body))
            .await
            .context("YouTube Music browse request")
    }

    async fn resolve_url(&self, url: &str, page_type: &str) -> Result<Option<String>> {
        let result = self
            .api
            .debug_send_request("navigation/resolve_url", object(json!({"url": url})))
            .await
            .context("Resolve YouTube Music link")?;
        let endpoint = &result["endpoint"]["browseEndpoint"];
        Ok(
            (endpoint.pointer(PAGE_TYPE).and_then(Value::as_str) == Some(page_type))
                .then(|| endpoint["browseId"].as_str().map(str::to_owned))
                .flatten(),
        )
    }

    pub async fn select(&self, source: Source) -> Result<Selection> {
        let (id, playlist) = match source {
            Source::Handle(url) => {
                let id = self
                    .resolve_url(&url, "MUSIC_PAGE_TYPE_ARTIST")
                    .await?
                    .filter(|id| source::channel(id))
                    .context("The handle did not resolve to a YouTube Music artist")?;
                return self.artist(&id).await;
            }
            Source::Artist(id) => return self.artist(&id).await,
            Source::Album(id) => (id, None),
            Source::Playlist(playlist) => {
                let url = format!("{}/playlist?list={playlist}", source::BASE);
                let id = self
                    .resolve_url(&url, "MUSIC_PAGE_TYPE_ALBUM")
                    .await?
                    .filter(|id| source::album(id))
                    .context("YouTube Music could not resolve this album playlist")?;
                (id, Some(playlist))
            }
        };
        Ok(Selection {
            owner: None,
            name: None,
            artwork: None,
            releases: BTreeMap::from([(
                id,
                Release {
                    full: true,
                    ..Release::default()
                },
            )]),
            playlist,
            top_songs: BTreeMap::new(),
        })
    }

    /// The Rust client currently omits related-artist carousels from get_artist.
    pub async fn related_artists(&self, id: &str) -> Result<Value> {
        let response = self.browse(json!({"browseId":id})).await?;
        let sections = response
            .pointer(SINGLE_COLUMN)
            .or_else(|| response.pointer(TWO_COLUMN))
            .and_then(Value::as_array)
            .context("Artist page has no shelves")?;
        let mut artists = vec![];
        for shelf in sections
            .iter()
            .filter_map(|s| s.get("musicCarouselShelfRenderer"))
        {
            for item in rows(&shelf["contents"])
                .iter()
                .filter_map(|i| i.get("musicTwoRowItemRenderer"))
            {
                let channel = text(&item["navigationEndpoint"]["browseEndpoint"]["browseId"]);
                if source::channel(channel) && channel != id {
                    artists.push(json!({"browseId":channel,"title":item["title"]["runs"][0]["text"],"thumbnails":item.pointer("/thumbnailRenderer/musicThumbnailRenderer/thumbnail/thumbnails")}));
                }
            }
        }
        Ok(Value::Array(artists))
    }

    async fn artist(&self, id: &str) -> Result<Selection> {
        let response = self.browse(json!({"browseId": id})).await?;
        let header = response
            .pointer(ARTIST_HEADER)
            .filter(|v| v.is_object())
            .context("YouTube Music did not return an artist profile")?;
        let owner = canonical_artist(header, id);
        let name = header
            .pointer("/title/runs/0/text")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned);
        let sections = response
            .pointer(SINGLE_COLUMN)
            .or_else(|| response.pointer(TWO_COLUMN))
            .and_then(Value::as_array)
            .context("YouTube Music artist has no catalog sections")?;
        let mut releases = BTreeMap::<String, Release>::new();
        for (short, endpoint, items) in release_shelves(sections) {
            for item in items.into_iter().flat_map(parse_albums) {
                if let Some(id) = item["browseId"].as_str().filter(|id| source::album(id)) {
                    let release = releases.entry(id.into()).or_default();
                    release.full = true;
                    release.short_release |= short;
                }
            }
            if let (Some(id), Some(params)) =
                (endpoint["browseId"].as_str(), endpoint["params"].as_str())
            {
                for id in self.release_shelf(id, params).await? {
                    let release = releases.entry(id).or_default();
                    release.full = true;
                    release.short_release |= short;
                }
            }
        }

        let mut top_songs = BTreeMap::new();
        if let Some(shelf) = sections
            .iter()
            .filter_map(|section| section.get("musicShelfRenderer"))
            .find(|shelf| {
                text(&shelf["title"]["runs"][0]["text"]).eq_ignore_ascii_case("Top songs")
                    || text(&shelf["title"]["runs"][0]["text"]).eq_ignore_ascii_case("Songs")
            })
        {
            if let Some(items) = shelf["contents"].as_array() {
                let songs = parse_playlist_items(items, false, false);
                for (rank, song) in songs.iter().enumerate() {
                    let video = text(&song["videoId"]);
                    if source::video(video) {
                        top_songs.entry(video.to_owned()).or_insert(rank);
                    }
                }
                add_profile_songs(&mut releases, &songs, &owner);
            }
            let id = text(
                &shelf["title"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"],
            );
            if id.starts_with("VL") {
                let playlist = tokio::time::timeout(
                    Duration::from_secs(120),
                    self.api.get_playlist(id, None, false, 0),
                )
                .await
                .context("Artist Top songs playlist timed out")?
                .context("Read artist Top songs playlist")?;
                if let Some(tracks) = playlist.get("tracks") {
                    add_profile_songs(&mut releases, rows(tracks), &owner);
                }
            }
        }
        Ok(Selection {
            owner: Some(owner),
            name,
            artwork: sidecars::artist_banner_url(header),
            releases,
            playlist: None,
            top_songs,
        })
    }

    async fn release_shelf(&self, id: &str, params: &str) -> Result<Vec<String>> {
        let mut body = json!({"browseId": id, "params": params});
        let response = self.browse(body.clone()).await?;
        let section = response
            .pointer(SINGLE_COLUMN)
            .or_else(|| response.pointer(TWO_COLUMN))
            .and_then(|v| v.get(0))
            .context("YouTube Music release shelf is missing")?;
        let grid = &section["gridRenderer"];
        let items = grid["items"]
            .as_array()
            .or_else(|| section["musicCarouselShelfRenderer"]["contents"].as_array())
            .context("YouTube Music release shelf has no items")?;
        let mut albums = parse_albums(items);
        let mut current = grid.clone();
        let mut seen = HashSet::new();
        body["context"] = initialize_context()
            .remove("context")
            .context("Missing client context")?;
        loop {
            let token = current.pointer("/continuations/0/nextContinuationData/continuation")
                .or_else(|| current["items"].as_array().and_then(|items| items.last())
                    .and_then(|item| item.pointer("/continuationItemRenderer/continuationEndpoint/continuationCommand/token")))
                .and_then(Value::as_str);
            let Some(token) = token else { break };
            if !seen.insert(token.to_owned()) || seen.len() > 250 {
                bail!("YouTube Music returned a repeated or excessive release continuation");
            }
            let page: Value = self
                .http
                .post(format!("{}/youtubei/v1/browse", source::BASE))
                .query(&[
                    ("prettyPrint", "false"),
                    ("ctoken", token),
                    ("continuation", token),
                ])
                .header("origin", source::BASE)
                .header("cookie", "SOCS=CAI")
                .json(&body)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            current = page.pointer("/continuationContents/gridContinuation").cloned().or_else(|| {
                page.pointer("/onResponseReceivedActions/0/appendContinuationItemsAction/continuationItems")
                    .map(|items| json!({"items": items}))
            }).context("YouTube Music release continuation has no grid")?;
            let items = current["items"]
                .as_array()
                .context("YouTube Music release continuation has no items")?;
            albums.extend(parse_albums(items));
        }
        Ok(albums
            .into_iter()
            .filter_map(|value| {
                value["browseId"]
                    .as_str()
                    .filter(|id| source::album(id))
                    .map(str::to_owned)
            })
            .collect())
    }

    pub async fn album(&self, id: &str, playlist: Option<&str>) -> Result<Album> {
        let (mut album, actual_playlist) =
            parse_album(self.browse(json!({"browseId": id})).await?)?;
        if let Some(playlist) = playlist
            && actual_playlist.as_deref() != Some(playlist)
        {
            bail!("The resolved album does not match the requested official playlist");
        }
        album.release.id = id.to_owned();
        Ok(album)
    }

    pub async fn track_credits(&self, video: &str) -> Result<Vec<Credit>> {
        Ok(self
            .song_row(video)
            .await?
            .map_or_else(Vec::new, |row| credits(&row["artists"])))
    }

    async fn song_row(&self, video: &str) -> Result<Option<Value>> {
        let result = self
            .api
            .get_watch_playlist(Some(video), None, 1, false, false)
            .await
            .context("Verify exact video credits")?;
        Ok(result
            .get("tracks")
            .map_or(&[][..], rows)
            .iter()
            .find(|row| row["videoId"].as_str() == Some(video))
            .cloned())
    }

    pub async fn song(&self, video: &str) -> Result<(Album, Track, u32)> {
        let row = match self.song_row(video).await {
            Ok(Some(row))
                if !text(&row["title"]).trim().is_empty()
                    && !credits(&row["artists"]).is_empty() =>
            {
                row
            }
            _ => {
                let player = self
                    .api
                    .get_song(video, None)
                    .await
                    .context("Look up exact YouTube video")?;
                let details = &player["videoDetails"];
                anyhow::ensure!(
                    details["videoId"].as_str() == Some(video),
                    "YouTube could not identify this song"
                );
                let status = text(&player["playabilityStatus"]["status"]);
                json!({
                    "title": details["title"],
                    "artists": [{"name": details["author"], "id": details["channelId"]}],
                    "thumbnail": details["thumbnail"]["thumbnails"],
                    "duration_seconds": text(&details["lengthSeconds"]).parse::<u64>().ok(),
                    "isAvailable": matches!(status, "OK" | "LOGIN_REQUIRED"),
                })
            }
        };
        let title = text(&row["title"]).trim();
        let artists = credits(&row["artists"]);
        anyhow::ensure!(
            !title.is_empty() && !artists.is_empty(),
            "The song is missing a title or artist"
        );
        let album_id = text(&row["album"]["id"]);
        if source::album(album_id)
            && let Ok(album) = self.album(album_id, None).await
            && let Some((index, track)) = album
                .tracks
                .iter()
                .enumerate()
                .find(|(_, track)| track.video == video)
        {
            let mut track = track.clone();
            if track.artists.is_empty() {
                track.artists = artists;
            }
            return Ok((album, track, index as u32 + 1));
        }
        let release = text(&row["album"]["name"]).trim();
        let album = Album {
            title: if release.is_empty() { title } else { release }.into(),
            release: ReleaseMetadata {
                id: album_id.into(),
                ..Default::default()
            },
            artists: artists.clone(),
            tracks: vec![],
            cover: sidecars::album_cover_url(&row["thumbnail"]),
            thumbnail: sidecars::album_thumbnail_url(&row["thumbnail"]),
        };
        let track = Track {
            soundcloud: None,
            video: video.into(),
            title: title.into(),
            artists,
            available: row["isAvailable"].as_bool() != Some(false),
            duration: row["duration_seconds"].as_u64().or_else(|| {
                text(&row["length"])
                    .split(':')
                    .try_fold(0u64, |total, part| {
                        total.checked_mul(60)?.checked_add(part.parse().ok()?)
                    })
            }),
        };
        Ok((album, track, 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires live YouTube Music access"]
    async fn reads_exact_official_album_playlist() -> Result<()> {
        let catalog = Catalog::new()?;
        let selected = catalog
            .select(Source::Playlist(
                "OLAK5uy_kFWN-xnngyMKXjIIu44EclXOvuqzNgcxo".into(),
            ))
            .await?;
        let (id, _) = selected
            .releases
            .first_key_value()
            .context("missing resolved album")?;
        assert_eq!(id, "MPREb_H972pglDHSJ");
        let album = catalog.album(id, selected.playlist.as_deref()).await?;
        assert_eq!(album.title, "I'm Happy When I'm Riding Me Hog EP");
        assert_eq!(album.tracks.len(), 4);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires live YouTube Music access"]
    async fn reads_full_large_artist_shelves() -> Result<()> {
        let catalog = Catalog::new()?;
        let selection = catalog
            .select(Source::Artist("UCmMUZbaYdNH0bEd1PAlAqsA".into()))
            .await?;
        let releases = selection
            .releases
            .values()
            .filter(|release| release.full)
            .count();
        let profile_songs: usize = selection
            .releases
            .values()
            .map(|release| release.songs.len())
            .sum();
        println!("{releases} full releases and {profile_songs} Top songs references");
        assert!(releases >= 40);
        assert!(profile_songs >= 40);
        Ok(())
    }

    #[test]
    fn canonical_share_id_is_distinct_from_subscription_id() {
        let header = json!({
            "subscriptionButton": {"subscribeButtonRenderer": {"channelId": "UCxEv_iTs2sB_i1xpdhGJtbA"}},
            "shareEndpoint": {"shareEntityEndpoint": {"serializedShareEntity": "GhhVQ1pTYUEwT1dCY0pSMXFvdzE3Qnp5MUE%3D"}}
        });
        assert_eq!(
            canonical_artist(&header, "UCxEv_iTs2sB_i1xpdhGJtbA"),
            "UCZSaA0OWBcJR1qow17Bzy1A"
        );
    }

    #[test]
    fn profile_video_variant_requires_a_unique_title_on_the_same_album() {
        let release = Release {
            short_release: false,
            full: false,
            songs: BTreeMap::from([("L_73pcQWevM".into(), "Frail Flight".into())]),
        };
        let track = |video: &str, title: &str| Track {
            soundcloud: None,
            video: video.into(),
            title: title.into(),
            artists: vec![],
            available: true,
            duration: None,
        };
        let mut album = Album {
            release: Default::default(),
            title: "Kasane Interlink".into(),
            cover: None,
            thumbnail: None,
            artists: vec![],
            tracks: vec![
                track("lJWzk4K9mjc", "Frail Flight"),
                track("YSBZFVSvqL0", "Character T"),
            ],
        };
        assert_eq!(
            release.profile_song(&album.tracks[0], &album),
            Some("L_73pcQWevM")
        );
        assert_eq!(release.profile_song(&album.tracks[1], &album), None);
        album.tracks.push(track("00000000001", "Frail Flight"));
        assert_eq!(release.profile_song(&album.tracks[0], &album), None);
    }

    #[test]
    fn parses_album_with_inherited_credits_left_unverified() -> Result<()> {
        let (album, _) = parse_album(serde_json::from_str(include_str!(
            "../../tests/fixtures/album.json"
        ))?)?;
        assert_eq!(album.release.kind.as_deref(), Some("Album"));
        assert_eq!(album.title, "Revival");
        assert_eq!(album.tracks.len(), 3);
        assert_eq!(album.tracks[0].video, "iKLU7z_xdYQ");
        assert!(album.tracks[0].artists.is_empty());
        Ok(())
    }
}
