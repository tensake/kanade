use anyhow::Result;
use tokio_rusqlite::rusqlite::{OptionalExtension, params};

use crate::catalog::ArtistMetrics;

use super::{Store, now};

const ARTIST_METRICS_TTL: i64 = 30 * 24 * 60 * 60;
const EMPTY_METRICS_TTL: i64 = 5 * 60;

impl Store {
    pub async fn artist_metrics(&self, url: String) -> Result<Option<ArtistMetrics>> {
        Ok(self.0.call(move |db| {
            db.query_row(
                "SELECT monthly_audience, subscribers FROM artist_metrics WHERE url=?1 AND expires_at>?2",
                params![url, now()],
                |row| Ok(ArtistMetrics {
                    monthly_audience: row.get(0)?,
                    subscribers: row.get(1)?,
                }),
            ).optional()
        }).await?)
    }

    pub async fn cache_artist_metrics(&self, url: String, metrics: ArtistMetrics) -> Result<()> {
        let ttl = if metrics.monthly_audience.is_some() || metrics.subscribers.is_some() {
            ARTIST_METRICS_TTL
        } else {
            EMPTY_METRICS_TTL
        };
        self.0
            .call(move |db| {
                let now = now();
                let tx = db.transaction()?;
                tx.execute("DELETE FROM artist_metrics WHERE expires_at<=?1", [now])?;
                tx.execute(
                    "INSERT INTO artist_metrics(url, monthly_audience, subscribers, expires_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(url) DO UPDATE SET monthly_audience=excluded.monthly_audience,
                    subscribers=excluded.subscribers, expires_at=excluded.expires_at
                 WHERE artist_metrics.expires_at<=excluded.expires_at",
                    params![
                        url,
                        metrics.monthly_audience,
                        metrics.subscribers,
                        now + ttl
                    ],
                )?;
                tx.commit()
            })
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn populated_metrics_expire_after_thirty_days_and_survive_reopening() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let store = Store::open(folder.path()).await?;
        let url = "https://music.youtube.com/@artist".to_owned();
        let start = now();
        store
            .cache_artist_metrics(
                url.clone(),
                ArtistMetrics {
                    monthly_audience: Some("3.2M".into()),
                    subscribers: Some("18.4K".into()),
                },
            )
            .await?;
        store
            .cache_artist_metrics(url.clone(), ArtistMetrics::default())
            .await?;
        drop(store);

        let store = Store::open(folder.path()).await?;
        let metrics = store
            .artist_metrics(url.clone())
            .await?
            .expect("fresh cache");
        assert_eq!(metrics.monthly_audience.as_deref(), Some("3.2M"));
        assert_eq!(metrics.subscribers.as_deref(), Some("18.4K"));
        let expires = store
            .0
            .call(move |db| {
                let expires: i64 =
                    db.query_row("SELECT expires_at FROM artist_metrics", [], |row| {
                        row.get(0)
                    })?;
                db.execute("UPDATE artist_metrics SET expires_at=?1", [now() - 1])?;
                Ok::<_, tokio_rusqlite::rusqlite::Error>(expires)
            })
            .await?;
        assert!((start + ARTIST_METRICS_TTL..=now() + ARTIST_METRICS_TTL).contains(&expires));
        assert!(store.artist_metrics(url).await?.is_none());
        Ok(())
    }
}
