use std::{
    collections::HashSet,
    fmt::Write,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{StatusCode, header};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use super::{Album, Catalog, Credit, Track, rows};

mod captions;

const LYRICS_LIMIT: usize = 256 * 1024;
const LRCLIB_DELAY: Duration = Duration::from_millis(300);
const USER_AGENT: &str = concat!("kanade/", env!("CARGO_PKG_VERSION"));
const SEARCH_DURATION_TOLERANCE: f64 = 5.0;

pub(crate) enum Lyrics {
    Timed(String),
    Plain(String),
}

impl Lyrics {
    pub fn file(&self) -> (&'static str, &str) {
        match self {
            Self::Timed(text) => ("lrc", text),
            Self::Plain(text) => ("txt", text),
        }
    }
}

fn lyric_text(value: &str) -> Option<&str> {
    let value = value.trim_start_matches('\u{feff}').trim();
    (!value.is_empty() && value.len() <= LYRICS_LIMIT && !value.contains('\0')).then_some(value)
}

fn plain(value: &str) -> Option<Lyrics> {
    lyric_text(value).map(|text| Lyrics::Plain(text.to_owned()))
}

fn timestamp_words(mut line: &str) -> Option<&str> {
    let original = line;
    while let Some((stamp, tail)) = line.strip_prefix('[').and_then(|s| s.split_once(']')) {
        let Some((minutes, rest)) = stamp.split_once(':') else {
            break;
        };
        let (seconds, fraction) = rest.split_once(['.', ':']).unwrap_or((rest, ""));
        if minutes.is_empty()
            || minutes.len() > 3
            || !minutes.bytes().all(|c| c.is_ascii_digit())
            || seconds.len() != 2
            || !seconds.parse::<u8>().is_ok_and(|value| value < 60)
            || !seconds.bytes().all(|c| c.is_ascii_digit())
            || (rest != seconds && !(1..=3).contains(&fraction.len()))
            || !fraction.bytes().all(|c| c.is_ascii_digit())
        {
            break;
        }
        line = tail;
    }
    (line.len() != original.len()).then(|| line.trim())
}

fn synced(value: &str) -> Option<Lyrics> {
    let text = lyric_text(value)?;
    text.lines()
        .any(|line| timestamp_words(line.trim()).is_some_and(|words| !words.is_empty()))
        .then(|| Lyrics::Timed(text.to_owned()))
}

fn youtube_lyrics(value: &Value) -> Option<Lyrics> {
    if let Some(text) = value.as_str() {
        return synced(text).or_else(|| plain(text));
    }
    let mut lrc = String::new();
    let mut untimed = Vec::new();
    let mut distinct_times = HashSet::new();
    for line in value.as_array()? {
        let Some(text) = line["text"].as_str() else {
            continue;
        };
        let at = line["start_time"].as_u64();
        for text in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
            untimed.push(text);
            if let Some(at) = at.filter(|at| *at < 60_000_000) {
                distinct_times.insert(at / 10);
                let (minutes, seconds, fraction) = (at / 60_000, at / 1000 % 60, at / 10 % 100);
                writeln!(lrc, "[{minutes:02}:{seconds:02}.{fraction:02}]{text}").ok()?;
            }
        }
        if lrc.len() > LYRICS_LIMIT {
            return None;
        }
    }
    if distinct_times.len() > 1 || untimed.len() == 1 {
        return synced(&lrc).or_else(|| plain(&untimed.join("\n")));
    }
    plain(&untimed.join("\n"))
}

fn full_width_ascii(c: char) -> char {
    if ('\u{ff01}'..='\u{ff5e}').contains(&c) {
        char::from_u32(c as u32 - 0xfee0).unwrap_or(c)
    } else {
        c
    }
}

fn normalized(value: &str) -> String {
    let mut result = String::new();
    let mut space = false;
    for c in value
        .chars()
        .map(full_width_ascii)
        .flat_map(char::to_lowercase)
    {
        if c.is_alphanumeric() {
            if space && !result.is_empty() {
                result.push(' ');
            }
            result.push(c);
            space = false;
        } else if !matches!(c, '\'' | '’' | '・') {
            space = true;
        }
    }
    result
}

fn without_feature(title: &str) -> &str {
    title
        .strip_suffix([')', '）', ']', '］'])
        .and_then(|title| title.rsplit_once(['(', '（', '[', '［']))
        .filter(|(_, suffix)| {
            let suffix = suffix.trim_start().to_ascii_lowercase();
            suffix.starts_with("feat. ")
                || suffix.starts_with("ft. ")
                || suffix.starts_with("featuring ")
        })
        .map_or(title, |(title, _)| title.trim_end())
}

fn east_asian(title: &str) -> bool {
    title.chars().any(|c| {
        matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
    })
}

fn version_label(title: &str) -> bool {
    matches!(
        normalized(title).split_whitespace().next(),
        Some(
            "live" | "acoustic" | "remix" | "remaster" | "remastered" | "instrumental" | "karaoke"
        )
    )
}

fn title_aliases<'a>(title: &'a str, album: &str) -> Vec<&'a str> {
    let title = title.trim();
    let mut aliases = vec![title];
    let core = without_feature(title);
    if let Some((first, second)) = core.split_once(" - ")
        && (east_asian(first) != east_asian(second) || normalized(second) == normalized(album))
        && !version_label(second)
    {
        aliases.extend([first.trim(), second.trim()]);
    } else if let Some((main, translation)) = core
        .strip_suffix([')', '）'])
        .and_then(|title| title.rsplit_once(['(', '（']))
        && east_asian(main) != east_asian(translation)
        && !version_label(translation)
    {
        aliases.extend([main.trim(), translation.trim()]);
    } else if core != title {
        aliases.push(core);
    }
    let mut seen = HashSet::new();
    aliases.retain(|title| {
        let key = normalized(title);
        !key.is_empty() && seen.insert(key)
    });
    aliases
}

struct Song<'a> {
    titles: Vec<&'a str>,
    title_keys: Vec<String>,
    album: &'a str,
    artists: Vec<&'a str>,
    artist_keys: Vec<String>,
    duration: Option<u64>,
}

impl<'a> Song<'a> {
    fn new(album: &'a Album, track: &'a Track, artists: &'a [Credit]) -> Self {
        let titles = title_aliases(&track.title, &album.title);
        let title_keys = titles.iter().map(|title| normalized(title)).collect();
        let mut names = Vec::new();
        let mut artist_keys = Vec::new();
        for credit in artists.iter().chain(&track.artists).chain(&album.artists) {
            let key = normalized(&credit.name);
            if !key.is_empty() && key != "various artists" && !artist_keys.contains(&key) {
                names.push(credit.name.trim());
                artist_keys.push(key);
            }
        }
        Self {
            titles,
            title_keys,
            album: &album.title,
            artists: names,
            artist_keys,
            duration: track.duration.filter(|duration| *duration > 0),
        }
    }

    fn rank<'s>(
        &self,
        title: &str,
        artists: impl IntoIterator<Item = &'s str>,
        duration: Option<f64>,
        tolerance: f64,
    ) -> Option<(u64, usize, usize)> {
        let full = normalized(title);
        let core = normalized(without_feature(title));
        let title_rank = self
            .title_keys
            .iter()
            .position(|key| *key == full || *key == core)?;
        let artist_rank = artists
            .into_iter()
            .flat_map(|artist| std::iter::once(artist).chain(artist.split([',', '&', '、', '/'])))
            .filter_map(|artist| {
                let key = normalized(artist);
                self.artist_keys
                    .iter()
                    .position(|expected| *expected == key)
            })
            .min()?;
        let delta = if let Some(expected) = self.duration {
            let duration = duration.filter(|duration| duration.is_finite() && *duration > 0.0)?;
            let delta = (duration - expected as f64).abs();
            if delta > tolerance {
                return None;
            }
            (delta * 1000.0).round() as u64
        } else {
            0
        };
        Some((delta, artist_rank, title_rank))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcRecord {
    track_name: String,
    artist_name: String,
    #[serde(default)]
    album_name: String,
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
}

impl LrcRecord {
    fn lyrics(&self) -> Option<Lyrics> {
        if self.instrumental {
            return None;
        }
        self.synced_lyrics.as_deref().and_then(synced).or_else(|| {
            self.plain_lyrics
                .as_deref()
                .and_then(|text| synced(text).or_else(|| plain(text)))
        })
    }
}

fn service_lrc(value: &str, heading: Option<(&str, &str)>) -> Option<Lyrics> {
    let text = lyric_text(value)?;
    let headings = heading.map(|(title, artist)| {
        [
            normalized(&format!("{title} {artist}")),
            normalized(&format!("{artist} {title}")),
        ]
    });
    let mut lrc = String::new();
    let mut untimed = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let timed = timestamp_words(line);
        let words = timed.unwrap_or(line);
        if words.contains("纯音乐，请欣赏") || words.contains("純音樂，請欣賞") {
            return None;
        }
        if words.split_once([':', '：']).is_some_and(|(role, _)| {
            matches!(
                normalized(role).as_str(),
                "作词"
                    | "作詞"
                    | "作曲"
                    | "编曲"
                    | "編曲"
                    | "制作人"
                    | "录音"
                    | "混音"
                    | "母带"
                    | "监制"
                    | "出品"
                    | "发行"
                    | "词"
                    | "曲"
                    | "lyricist"
                    | "composer"
                    | "arranger"
                    | "producer"
                    | "lyrics by"
                    | "music by"
                    | "written by"
                    | "composed by"
                    | "produced by"
            )
        }) || headings
            .as_ref()
            .is_some_and(|headings| headings.contains(&normalized(words)))
        {
            continue;
        }
        if timed.is_some() || line.starts_with("[offset:") {
            writeln!(lrc, "{line}").ok()?;
        }
        if !words.is_empty() && !(words.starts_with('[') && words.ends_with(']')) {
            untimed.push(words);
        }
    }
    synced(&lrc).or_else(|| plain(&untimed.join("\n")))
}

fn value_id(value: &Value) -> Option<String> {
    value.as_u64().map(|id| id.to_string()).or_else(|| {
        value
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    })
}

impl Catalog {
    async fn video_lyrics(&mut self, video: &str) -> Result<Option<Lyrics>> {
        let queue = self
            .api
            .get_watch_playlist(Some(video), None, 1, false, false)
            .await?;
        if queue
            .get("tracks")
            .and_then(|tracks| rows(tracks).first())
            .and_then(|track| track["videoId"].as_str())
            != Some(video)
        {
            return Ok(None);
        }
        let Some(id) = queue.get("lyrics").and_then(Value::as_str) else {
            return Ok(None);
        };
        let timed = self.api.get_lyrics(id, true).await;
        let mobile = timed
            .as_ref()
            .ok()
            .and_then(|result| result.as_ref())
            .and_then(|payload| payload.get("lyrics"))
            .and_then(youtube_lyrics);
        if matches!(mobile, Some(Lyrics::Timed(_))) {
            return Ok(mobile);
        }
        match self.api.get_lyrics(id, false).await {
            Ok(result) => Ok(result
                .and_then(|payload| payload.get("lyrics").and_then(youtube_lyrics))
                .or(mobile)),
            Err(_) if mobile.is_some() => Ok(mobile),
            Err(error) => Err(error.into()),
        }
    }

    async fn lrclib_json<T: DeserializeOwned>(
        &mut self,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<T>> {
        if let Some(after) = self.lrclib_after {
            if after.saturating_duration_since(Instant::now()) > LRCLIB_DELAY {
                return Ok(None);
            }
            tokio::time::sleep_until(after.into()).await;
        }
        let response = self
            .http
            .get(format!("https://lrclib.net/api/{endpoint}"))
            .timeout(Duration::from_secs(10))
            .header(header::USER_AGENT, USER_AGENT)
            .query(query)
            .send()
            .await;
        self.lrclib_after = Some(Instant::now() + LRCLIB_DELAY);
        let response = response?;
        match response.status() {
            StatusCode::TOO_MANY_REQUESTS => {
                let seconds = response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(60);
                self.lrclib_after = Instant::now().checked_add(Duration::from_secs(seconds));
                Ok(None)
            }
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::OK => Ok(Some(response.json().await.context("Read LRCLIB response")?)),
            status => anyhow::bail!("LRCLIB returned HTTP {status}"),
        }
    }

    async fn lrclib_lyrics(&mut self, song: &Song<'_>) -> Result<Option<Lyrics>> {
        let (Some(&title), Some(&artist)) = (song.titles.first(), song.artists.first()) else {
            return Ok(None);
        };
        let mut best_plain = None;
        if let Some(duration) = song.duration {
            let exact_title = song
                .titles
                .iter()
                .copied()
                .find(|title| normalized(title) == normalized(song.album))
                .unwrap_or(title);
            let duration = duration.to_string();
            let exact = self
                .lrclib_json::<LrcRecord>(
                    "get",
                    &[
                        ("track_name", exact_title),
                        ("artist_name", artist),
                        ("album_name", song.album),
                        ("duration", &duration),
                    ],
                )
                .await?;
            if let Some(record) = exact
                && song
                    .rank(
                        &record.track_name,
                        [&*record.artist_name],
                        record.duration,
                        2.0,
                    )
                    .is_some()
                && normalized(&record.album_name) == normalized(song.album)
            {
                best_plain = record.lyrics();
                if matches!(best_plain, Some(Lyrics::Timed(_))) {
                    return Ok(best_plain);
                }
            }
        }
        for &title in &song.titles {
            let Some(records) = self
                .lrclib_json::<Vec<LrcRecord>>(
                    "search",
                    &[("track_name", title), ("artist_name", artist)],
                )
                .await?
            else {
                continue;
            };
            let best = records
                .iter()
                .filter_map(|record| {
                    let rank = song.rank(
                        &record.track_name,
                        [&*record.artist_name],
                        record.duration,
                        SEARCH_DURATION_TOLERANCE,
                    )?;
                    let lyrics = record.lyrics()?;
                    let different_album = normalized(song.album) != normalized(&record.album_name);
                    Some((
                        (matches!(lyrics, Lyrics::Plain(_)), rank, different_album),
                        lyrics,
                    ))
                })
                .min_by_key(|(rank, _)| *rank)
                .map(|(_, lyrics)| lyrics);
            match best {
                Some(lyrics @ Lyrics::Timed(_)) => return Ok(Some(lyrics)),
                Some(lyrics) => {
                    best_plain.get_or_insert(lyrics);
                }
                None => {}
            }
        }
        Ok(best_plain)
    }

    async fn provider_json(&self, url: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut request = self
            .http
            .get(url)
            .timeout(Duration::from_secs(10))
            .header(header::USER_AGENT, USER_AGENT)
            .query(query);
        if url.starts_with("https://music.163.com/") {
            request = request.header(header::REFERER, "https://music.163.com/");
        }
        let response = request.send().await?;
        ensure!(
            response.status().is_success(),
            "HTTP {} from {url}",
            response.status()
        );
        Ok(response.json().await?)
    }

    async fn netease_lyrics(&self, song: &Song<'_>) -> Result<Option<Lyrics>> {
        let Some(artist) = song.artists.first() else {
            return Ok(None);
        };
        let mut seen = HashSet::new();
        let mut best_plain = None;
        for title in &song.titles {
            let search = format!("{artist} {title}");
            let response = self
                .provider_json(
                    "https://music.163.com/api/search/get",
                    &[
                        ("s", &search),
                        ("type", "1"),
                        ("limit", "10"),
                        ("offset", "0"),
                    ],
                )
                .await?;
            let mut hits: Vec<_> = rows(&response["result"]["songs"])
                .iter()
                .filter_map(|hit| {
                    let name = hit["name"].as_str()?;
                    let names = rows(&hit["artists"])
                        .iter()
                        .filter_map(|artist| artist["name"].as_str());
                    let duration = hit["duration"].as_f64().map(|ms| ms / 1000.0);
                    Some((
                        song.rank(name, names, duration, SEARCH_DURATION_TOLERANCE)?,
                        value_id(&hit["id"])?,
                    ))
                })
                .collect();
            hits.sort_by_key(|(rank, _)| *rank);
            for (_, id) in hits
                .into_iter()
                .filter(|(_, id)| seen.insert(id.clone()))
                .take(3)
            {
                let payload = self
                    .provider_json(
                        "https://music.163.com/api/song/lyric",
                        &[("id", &id), ("lv", "1"), ("kv", "1"), ("tv", "-1")],
                    )
                    .await?;
                if payload["nolyric"].as_bool() == Some(true)
                    || payload["uncollected"].as_bool() == Some(true)
                {
                    continue;
                }
                match payload["lrc"]["lyric"]
                    .as_str()
                    .and_then(|text| service_lrc(text, None))
                {
                    Some(lyrics @ Lyrics::Timed(_)) => return Ok(Some(lyrics)),
                    Some(lyrics) => {
                        best_plain.get_or_insert(lyrics);
                    }
                    None => {}
                }
            }
        }
        Ok(best_plain)
    }

    async fn kugou_lyrics(&self, song: &Song<'_>) -> Result<Option<Lyrics>> {
        let Some(artist) = song.artists.first() else {
            return Ok(None);
        };
        let duration = song
            .duration
            .map(|secs| secs.saturating_mul(1000).to_string())
            .unwrap_or_default();
        let mut seen = HashSet::new();
        for title in &song.titles {
            let keyword = format!("{artist} - {title}");
            let response = self
                .provider_json(
                    "https://lyrics.kugou.com/search",
                    &[
                        ("ver", "1"),
                        ("man", "yes"),
                        ("client", "pc"),
                        ("keyword", &keyword),
                        ("duration", &duration),
                        ("hash", ""),
                    ],
                )
                .await?;
            let mut hits: Vec<_> = rows(&response["candidates"])
                .iter()
                .filter_map(|hit| {
                    let title = hit["song"].as_str()?;
                    let artist = hit["singer"].as_str()?;
                    let duration = hit["duration"].as_f64().map(|ms| ms / 1000.0);
                    Some((
                        song.rank(title, [artist], duration, SEARCH_DURATION_TOLERANCE)?,
                        value_id(&hit["id"])?,
                        hit["accesskey"].as_str()?,
                        title,
                        artist,
                    ))
                })
                .collect();
            hits.sort_by_key(|(rank, ..)| *rank);
            for (_, id, key, title, artist) in hits
                .into_iter()
                .filter(|(_, id, ..)| seen.insert(id.clone()))
                .take(3)
            {
                let payload = self
                    .provider_json(
                        "https://lyrics.kugou.com/download",
                        &[
                            ("ver", "1"),
                            ("client", "pc"),
                            ("id", &id),
                            ("accesskey", key),
                            ("fmt", "lrc"),
                            ("charset", "utf8"),
                        ],
                    )
                    .await?;
                let Some(content) = payload["content"]
                    .as_str()
                    .filter(|content| content.len() <= LYRICS_LIMIT * 2)
                else {
                    continue;
                };
                if let Ok(bytes) = STANDARD.decode(content.trim())
                    && let Ok(text) = std::str::from_utf8(&bytes)
                    && let Some(lyrics @ Lyrics::Timed(_)) =
                        service_lrc(text, Some((title, artist)))
                {
                    return Ok(Some(lyrics));
                }
            }
        }
        Ok(None)
    }

    pub async fn lyrics(
        &mut self,
        album: &Album,
        track: &Track,
        artists: &[Credit],
    ) -> Result<Option<Lyrics>> {
        let song = Song::new(album, track, artists);
        let mut best_plain = None;
        let mut first_error = None;
        let mut record = |name, result: Result<Option<Lyrics>>| match result {
            Ok(Some(lyrics @ Lyrics::Timed(_))) => Some(lyrics),
            Ok(Some(lyrics)) => {
                best_plain.get_or_insert(lyrics);
                None
            }
            Ok(None) => None,
            Err(error) => {
                first_error.get_or_insert_with(|| error.context(name));
                None
            }
        };
        if !track.video.is_empty()
            && let Some(lyrics) = record("YouTube Music", self.video_lyrics(&track.video).await)
        {
            return Ok(Some(lyrics));
        }
        if let Some(lyrics) = record("LRCLIB", self.lrclib_lyrics(&song).await) {
            return Ok(Some(lyrics));
        }
        if let Some(lyrics) = record("NetEase", self.netease_lyrics(&song).await) {
            return Ok(Some(lyrics));
        }
        if let Some(lyrics) = record("Kugou", self.kugou_lyrics(&song).await) {
            return Ok(Some(lyrics));
        }
        if !track.video.is_empty()
            && let Some(lyrics) = record(
                "YouTube captions",
                captions::lyrics(&track.video, &track.title, song.duration).await,
            )
        {
            return Ok(Some(lyrics));
        }
        match (best_plain, first_error) {
            (None, Some(error)) => Err(error),
            (lyrics, _) => Ok(lyrics),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn credit(name: &str) -> Credit {
        Credit {
            name: name.into(),
            id: None,
        }
    }

    #[test]
    fn matches_bilingual_titles_and_feature_credits_without_accepting_other_recordings() {
        let album = Album {
            release: Default::default(),
            title: "Compilation".into(),
            artists: vec![credit("Various Artists")],
            tracks: vec![],
            cover: None,
            thumbnail: None,
        };
        let track = Track {
            soundcloud: None,
            video: String::new(),
            title: "フレフラ - Frail Flight (feat. Kasane Teto)".into(),
            artists: vec![credit("Chenomio")],
            available: true,
            duration: Some(156),
        };
        let song = Song::new(&album, &track, &[]);
        assert!(
            song.rank(
                "フレフラ (feat. 重音テト)",
                ["Chenomio"],
                Some(155.668),
                5.0
            )
            .is_some()
        );
        assert!(
            song.rank("Frail Flight", ["CHENOMIO, 重音テト"], Some(156.0), 5.0)
                .is_some()
        );
        assert!(
            song.rank("Frail Flight (Live)", ["Chenomio"], Some(156.0), 5.0)
                .is_none()
        );
        assert!(
            song.rank("Frail Flight", ["Another artist"], Some(156.0), 5.0)
                .is_none()
        );
        assert!(
            song.rank("Frail Flight", ["Chenomio"], Some(210.0), 5.0)
                .is_none()
        );
        assert!(song.rank("Frail Flight", ["Chenomio"], None, 5.0).is_none());
        assert_eq!(
            title_aliases("フレフラ - Live", "Live"),
            ["フレフラ - Live"]
        );
    }

    #[test]
    fn converts_youtube_lyrics_and_retains_untimed_fallback() {
        let lyrics = youtube_lyrics(&json!([
            {"start_time": 1900, "text": "First line"},
            {"start_time": 62150, "text": "Second line"}
        ]))
        .unwrap();
        assert_eq!(
            lyrics.file(),
            ("lrc", "[00:01.90]First line\n[01:02.15]Second line")
        );
        assert_eq!(
            youtube_lyrics(&json!([{"text": "Missing time"}]))
                .unwrap()
                .file(),
            ("txt", "Missing time")
        );
        assert_eq!(
            youtube_lyrics(&json!("[00:00.50]Timed text"))
                .unwrap()
                .file()
                .0,
            "lrc"
        );
        assert_eq!(
            youtube_lyrics(&json!([
                {"start_time": 0, "text": "First"},
                {"start_time": 0, "text": "Second"}
            ]))
            .unwrap()
            .file(),
            ("txt", "First\nSecond")
        );
    }

    #[test]
    fn requires_an_actual_timed_lyric_and_keeps_offsets_and_repeat_tags() {
        assert!(synced("[ti:Title]\n[00:00.00]\n[00:66.00]Invalid time").is_none());
        assert!(service_lrc("[00:00]纯音乐，请欣赏", None).is_none());
        let source = "\u{feff}[ar:Artist]\n[offset:-300]\n[00:00.000]Artist - Track\n[00:00.00]作曲：Artist\n[00:05.12][00:15.12]Chorus";
        assert_eq!(
            service_lrc(source, Some(("Track", "Artist")))
                .unwrap()
                .file(),
            ("lrc", "[offset:-300]\n[00:05.12][00:15.12]Chorus")
        );
        assert_eq!(
            service_lrc("[ti:Title]\nPlain text", None).unwrap().file(),
            ("txt", "Plain text")
        );
    }
}
