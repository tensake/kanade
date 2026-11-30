use std::{
    fmt::Write,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use reqwest::{StatusCode, header};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::{Album, Catalog, Credit, Track, rows};

const COVER_LIMIT: usize = 8 * 1024 * 1024;
const LYRICS_LIMIT: usize = 256 * 1024;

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

fn lyric_text(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= LYRICS_LIMIT).then(|| value.to_owned())
}

fn youtube_lyrics(value: &Value) -> Option<Lyrics> {
    if let Some(text) = value.as_str() {
        return lyric_text(text).map(Lyrics::Plain);
    }
    let mut lrc = String::new();
    for line in value.as_array()? {
        let Some(at) = line["start_time"].as_u64() else {
            continue;
        };
        let Some(text) = line["text"].as_str() else {
            continue;
        };
        let (minutes, seconds, fraction) = (at / 60_000, at / 1000 % 60, at / 10 % 100);
        for text in text.lines().filter(|s| !s.trim().is_empty()) {
            writeln!(lrc, "[{minutes:02}:{seconds:02}.{fraction:02}]{text}").ok()?;
        }
        if lrc.len() > LYRICS_LIMIT {
            return None;
        }
    }
    (!lrc.is_empty()).then_some(Lyrics::Timed(lrc))
}

fn artwork_options(thumbnails: &Value) -> impl Iterator<Item = (u64, u64, Url)> + '_ {
    rows(thumbnails).iter().filter_map(|thumbnail| {
        let url = Url::parse(thumbnail["url"].as_str()?).ok()?;
        let host = url.host_str()?;
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !(host.ends_with(".googleusercontent.com") || host == "i.ytimg.com")
        {
            return None;
        }
        let width = thumbnail["width"].as_u64().unwrap_or_default();
        let height = thumbnail["height"].as_u64().unwrap_or_default();
        Some((width, height, url))
    })
}

pub(super) fn album_cover_url(thumbnails: &Value) -> Option<Url> {
    artwork_options(thumbnails)
        .max_by_key(|(width, height, _)| (width == height, *width.min(height)))
        .map(|(_, _, url)| url)
}

pub(super) fn album_thumbnail_url(thumbnails: &Value) -> Option<Url> {
    artwork_options(thumbnails)
        .min_by_key(|(width, height, _)| {
            let size = *width.min(height);
            (width != height, size < 96, size.abs_diff(96))
        })
        .map(|(_, _, url)| url)
}

pub(super) fn artist_banner_url(header: &Value) -> Option<Url> {
    [
        "/foregroundThumbnail/musicThumbnailRenderer/thumbnail/thumbnails",
        "/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails",
        "/thumbnail/thumbnails",
        "/thumbnail/croppedSquareThumbnailRenderer/thumbnail/thumbnails",
    ]
    .into_iter()
    .filter_map(|path| header.pointer(path))
    .flat_map(artwork_options)
    .max_by_key(|(width, height, _)| (width > height, width.saturating_mul(*height)))
    .map(|(_, _, url)| url)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcRecord {
    track_name: String,
    artist_name: String,
    album_name: String,
    duration: f64,
    instrumental: bool,
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
}

impl Catalog {
    pub async fn cover_bytes(&self, url: &Url) -> Result<Vec<u8>> {
        let mut response = self
            .http
            .get(url.clone())
            .send()
            .await?
            .error_for_status()?;
        let image_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if !matches!(
            image_type.split(';').next(),
            Some("image/jpeg" | "image/png" | "image/webp")
        ) {
            bail!("Unexpected album artwork type");
        }
        let mut result = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if result.len() + chunk.len() > COVER_LIMIT {
                bail!("Album artwork exceeds 8 MiB");
            }
            result.extend_from_slice(&chunk);
        }
        Ok(result)
    }

    async fn video_lyrics(&mut self, video: &str) -> Result<Option<Lyrics>> {
        let queue = self
            .api
            .get_watch_playlist(Some(video), None, 1, false, false)
            .await?;
        if !queue.get("tracks").is_some_and(|tracks| {
            rows(tracks)
                .iter()
                .any(|track| track["videoId"].as_str() == Some(video))
        }) {
            return Ok(None);
        }
        let Some(id) = queue.get("lyrics").and_then(Value::as_str) else {
            return Ok(None);
        };
        if let Ok(Some(payload)) = self.api.get_lyrics(id, true).await
            && let Some(lyrics @ Lyrics::Timed(_)) = payload.get("lyrics").and_then(youtube_lyrics)
        {
            return Ok(Some(lyrics));
        }
        Ok(self
            .api
            .get_lyrics(id, false)
            .await?
            .and_then(|payload| payload.get("lyrics").and_then(youtube_lyrics)))
    }

    async fn lrclib(
        &mut self,
        album: &Album,
        track: &Track,
        artists: &[Credit],
    ) -> Result<Option<Lyrics>> {
        let (Some(artist), Some(duration)) = (
            artists.first(),
            track.duration.filter(|s| (1..=3600).contains(s)),
        ) else {
            return Ok(None);
        };
        // A bilingual single can list its translated title separately in LRCLIB.
        // Use that title only when the release title itself confirms it.
        let title = track
            .title
            .rsplit_once(" - ")
            .map(|(_, translated)| translated)
            .filter(|translated| *translated == album.title)
            .unwrap_or(&track.title);

        if let Some(after) = self.lrclib_after {
            if after.saturating_duration_since(Instant::now()) > Duration::from_millis(300) {
                return Ok(None);
            }
            tokio::time::sleep_until(after.into()).await;
        }
        let response = self
            .http
            .get("https://lrclib.net/api/get")
            .timeout(Duration::from_secs(10))
            .header(
                header::USER_AGENT,
                concat!("Audio Audit/", env!("CARGO_PKG_VERSION")),
            )
            .query(&[
                ("track_name", title),
                ("artist_name", artist.name.as_str()),
                ("album_name", album.title.as_str()),
                ("duration", &duration.to_string()),
            ])
            .send()
            .await;
        self.lrclib_after = Some(Instant::now() + Duration::from_millis(300));
        let response = response?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            let seconds = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(60);
            self.lrclib_after = Instant::now().checked_add(Duration::from_secs(seconds));
            return Ok(None);
        }
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }

        let record: LrcRecord = response
            .error_for_status()?
            .json()
            .await
            .context("Read LRCLIB record")?;
        let same =
            |first: &str, second: &str| first.trim().to_lowercase() == second.trim().to_lowercase();
        if record.instrumental
            || !same(&record.track_name, title)
            || !same(&record.artist_name, &artist.name)
            || !same(&record.album_name, &album.title)
            || (record.duration - duration as f64).abs() > 2.0
        {
            return Ok(None);
        }
        Ok(record
            .synced_lyrics
            .as_deref()
            .and_then(lyric_text)
            .map(Lyrics::Timed)
            .or_else(|| {
                record
                    .plain_lyrics
                    .as_deref()
                    .and_then(lyric_text)
                    .map(Lyrics::Plain)
            }))
    }

    pub async fn lyrics(
        &mut self,
        album: &Album,
        track: &Track,
        artists: &[Credit],
    ) -> Result<Option<Lyrics>> {
        let youtube = self.video_lyrics(&track.video).await;
        if matches!(youtube, Ok(Some(Lyrics::Timed(_)))) {
            return youtube;
        }
        match self.lrclib(album, track, artists).await {
            Ok(Some(timed @ Lyrics::Timed(_))) => Ok(Some(timed)),
            other => match youtube {
                Ok(Some(plain)) => Ok(Some(plain)),
                Ok(None) => other,
                Err(error) => other.ok().flatten().map(Some).ok_or(error),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn converts_provider_timestamps_to_lrc() {
        let lyrics = youtube_lyrics(&json!([
            {"start_time": 1900, "text": "First line"},
            {"start_time": 62150, "text": "Second line"}
        ]))
        .unwrap();
        assert_eq!(
            lyrics.file(),
            ("lrc", "[00:01.90]First line\n[01:02.15]Second line\n")
        );
    }
}
