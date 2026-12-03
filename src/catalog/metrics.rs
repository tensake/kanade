use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use super::{ARTIST_HEADER, Catalog, Source, canonical_artist, source};

#[derive(Clone, Default, Serialize)]
pub(crate) struct ArtistMetrics {
    pub monthly_audience: Option<String>,
    pub subscribers: Option<String>,
}

fn display_metric(value: &Value, suffix: &str) -> Option<String> {
    let text = value.as_str()?.trim();
    let text = text.strip_suffix(suffix).unwrap_or(text).trim();
    (!text.is_empty() && text.chars().any(|ch| ch.is_ascii_digit())).then(|| text.to_owned())
}

impl Catalog {
    pub async fn artist_metrics(&self, source: Source) -> ArtistMetrics {
        let url = source.url();
        let (mut id, handle) = match source {
            Source::Artist(id) => (Some(id), None),
            Source::Handle(url) => {
                let handle = url
                    .strip_prefix(source::BASE)
                    .and_then(|path| path.strip_prefix('/'))
                    .and_then(|path| {
                        percent_encoding::percent_decode_str(path)
                            .decode_utf8()
                            .ok()
                    })
                    .map(|value| value.into_owned());
                (None, handle)
            }
            _ => return ArtistMetrics::default(),
        };
        let header = tokio::time::timeout(Duration::from_secs(8), async {
            let browse_id = if let Some(id) = &id {
                id.clone()
            } else {
                self.resolve_url(&url, "MUSIC_PAGE_TYPE_ARTIST")
                    .await
                    .ok()??
            };
            let response = self.browse(json!({"browseId": browse_id})).await.ok()?;
            let header = response.pointer(ARTIST_HEADER)?.clone();
            Some((canonical_artist(&header, &browse_id), header))
        })
        .await
        .ok()
        .flatten();

        let mut metrics = ArtistMetrics::default();
        if let Some((owner, header)) = header {
            id = Some(owner);
            metrics.monthly_audience = display_metric(
                &header["monthlyListenerCount"]["runs"][0]["text"],
                " monthly audience",
            );
            metrics.subscribers = display_metric(
                &header["subscriptionButton"]["subscribeButtonRenderer"]["subscriberCountText"]["runs"]
                    [0]["text"],
                " subscribers",
            );
        }
        if let Ok(key) = std::env::var("YOUTUBE_API_KEY")
            && !key.trim().is_empty()
            && let Some(subscribers) = self
                .public_subscribers(key.trim(), id.as_deref(), handle.as_deref())
                .await
        {
            metrics.subscribers = Some(subscribers);
        }
        metrics
    }

    async fn public_subscribers(
        &self,
        key: &str,
        id: Option<&str>,
        handle: Option<&str>,
    ) -> Option<String> {
        let selection = if let Some(id) = id {
            ("id", id)
        } else {
            ("forHandle", handle?)
        };
        let result: Value = self
            .http
            .get("https://www.googleapis.com/youtube/v3/channels")
            .header("x-goog-api-key", key)
            .query(&[("part", "statistics"), selection])
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()?;
        let statistics = &result["items"][0]["statistics"];
        if statistics["hiddenSubscriberCount"].as_bool() == Some(true) {
            return None;
        }
        let count = statistics["subscriberCount"]
            .as_str()?
            .parse::<u64>()
            .ok()?
            .to_string();
        let mut grouped = String::new();
        for (index, ch) in count.chars().enumerate() {
            if index > 0 && (count.len() - index).is_multiple_of(3) {
                grouped.push(',');
            }
            grouped.push(ch);
        }
        Some(grouped)
    }
}
