use std::{collections::HashMap, path::Path, time::Duration};

use anyhow::Result;

use super::{Store, now, params};

#[derive(Default)]
pub(crate) struct SidecarRetries(HashMap<Vec<u8>, SidecarRetry>);

struct SidecarRetry {
    stamp: Vec<u8>,
    cover: bool,
    lyrics: bool,
}

impl SidecarRetries {
    pub fn for_song(&self, path: &Path, stamp: &[u8]) -> (bool, bool) {
        self.0
            .get(path.as_os_str().as_encoded_bytes())
            .filter(|retry| retry.stamp == stamp)
            .map_or((false, false), |retry| (retry.cover, retry.lyrics))
    }
}

impl Store {
    pub async fn doctor_sidecar_retries(&self) -> Result<SidecarRetries> {
        let retries = self
            .0
            .call(|db| {
                let now = now();
                db.execute(
                    "DELETE FROM doctor_sidecar_retries WHERE cover_until <= ?1 AND lyrics_until <= ?1",
                    [now],
                )?;
                let mut query = db.prepare(
                    "SELECT path, stamp, cover_until > ?1, lyrics_until > ?1 FROM doctor_sidecar_retries",
                )?;
                query
                    .query_map([now], |row| {
                        Ok((
                            row.get(0)?,
                            SidecarRetry {
                                stamp: row.get(1)?,
                                cover: row.get(2)?,
                                lyrics: row.get(3)?,
                            },
                        ))
                    })?
                    .collect()
            })
            .await?;
        Ok(SidecarRetries(retries))
    }

    pub async fn record_doctor_sidecar_retry(
        &self,
        path: &Path,
        stamp: Vec<u8>,
        cover: Option<Duration>,
        lyrics: Option<Duration>,
    ) -> Result<()> {
        let path = path.as_os_str().as_encoded_bytes().to_vec();
        self.0
            .call(move |db| {
                let now = now();
                let until = |delay: Option<Duration>| delay.map_or(0, |d| now + d.as_secs() as i64);
                db.execute(
                    "INSERT INTO doctor_sidecar_retries (path, stamp, cover_until, lyrics_until)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(path) DO UPDATE SET
                        stamp=excluded.stamp,
                        cover_until=CASE WHEN ?3=0 AND stamp=?2 THEN cover_until ELSE ?3 END,
                        lyrics_until=CASE WHEN ?4=0 AND stamp=?2 THEN lyrics_until ELSE ?4 END",
                    params![path, stamp, until(cover), until(lyrics)],
                )
            })
            .await?;
        Ok(())
    }
}
