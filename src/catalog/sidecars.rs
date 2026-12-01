use anyhow::{Result, bail};
use reqwest::header;
use serde_json::Value;
use url::Url;

use super::{Catalog, rows};

const COVER_LIMIT: usize = 8 * 1024 * 1024;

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
}

impl Catalog {
    pub async fn doctor_watch_cover(&self, url: &Url) -> Result<Vec<u8>> {
        if url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("yt3.googleusercontent.com" | "lh3.googleusercontent.com")
            )
            && let Some((path, size)) = url.path().rsplit_once('=')
            && size.starts_with('w')
        {
            let mut larger = url.clone();
            larger.set_path(&format!("{path}=w1200-h1200-l90-rj"));
            if let Ok(cover) = self.cover_bytes(&larger).await {
                return Ok(cover);
            }
        }
        self.cover_bytes(url).await
    }

    /// Look up an album by both credits. Never use the first text-search hit blindly.
    pub async fn doctor_cover(&self, artist: &str, album: &str) -> Result<Option<Vec<u8>>> {
        fn identity(value: &str) -> String {
            value
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        }
        let response: Value = self
            .http
            .get("https://itunes.apple.com/search")
            .query(&[
                ("term", &format!("{artist} {album}")[..]),
                ("entity", "album"),
                ("limit", "25"),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let Some(results) = response["results"].as_array() else {
            return Ok(None);
        };
        let artist = identity(artist);
        let album = identity(album);
        for hit in results {
            if !hit["artistName"]
                .as_str()
                .is_some_and(|name| identity(name) == artist)
                || !hit["collectionName"]
                    .as_str()
                    .is_some_and(|name| identity(name) == album)
            {
                continue;
            }
            let Some(url) = hit["artworkUrl100"]
                .as_str()
                .and_then(|url| Url::parse(&url.replace("/100x100bb", "/1200x1200bb")).ok())
                .filter(|url| {
                    url.scheme() == "https"
                        && url
                            .host_str()
                            .is_some_and(|host| host.ends_with(".mzstatic.com"))
                })
            else {
                continue;
            };
            return self.cover_bytes(&url).await.map(Some);
        }
        Ok(None)
    }
}
