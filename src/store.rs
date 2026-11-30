use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::settings::{DEFAULT_LAYOUT, DownloadSettings};
use tokio_rusqlite::{
    Connection,
    rusqlite::{OptionalExtension, Row, TransactionBehavior, params},
};

pub(crate) const PAGE_SIZE: i64 = 24;
const COLUMNS: &str = "id, label, url, enabled, status, phase, revision, source_name, new_only, synced_songs, synced_albums";

#[derive(Clone)]
pub(crate) struct Store(Connection);

#[derive(Clone)]
pub(crate) struct Watch {
    pub id: i64,
    pub label: String,
    pub url: String,
    pub enabled: bool,
    pub status: String,
    pub phase: String,
    revision: i64,
    pub source_name: Option<String>,
    pub new_only: bool,
    pub baseline: Option<String>,
    pub synced_songs: i64,
    pub synced_albums: i64,
}

#[derive(Clone)]
pub(crate) struct ScanResult {
    pub status: String,
    pub success: bool,
    pub source_name: Option<String>,
    pub baseline: Option<String>,
    pub counts: Option<(i64, i64)>,
}

#[derive(Deserialize)]
struct OldWatch {
    label: String,
    url: String,
    enabled: bool,
    status: String,
}

fn row(row: &Row<'_>) -> tokio_rusqlite::rusqlite::Result<Watch> {
    Ok(Watch {
        id: row.get(0)?,
        label: row.get(1)?,
        url: row.get(2)?,
        enabled: row.get(3)?,
        status: row.get(4)?,
        phase: row.get(5)?,
        revision: row.get(6)?,
        source_name: row.get(7)?,
        new_only: row.get(8)?,
        baseline: row.get(11)?,
        synced_songs: row.get(9)?,
        synced_albums: row.get(10)?,
    })
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

impl Store {
    pub async fn open(data: &Path) -> Result<Self> {
        let db_path = data.join("audio-audit.sqlite3");
        let old_db = data.join("release-watch.sqlite3");
        if !db_path.try_exists()? && old_db.try_exists()? {
            let staged = tempfile::NamedTempFile::new_in(data)?;
            let destination = staged
                .path()
                .to_str()
                .context("Invalid database path")?
                .to_owned();
            let original = Connection::open(old_db).await?;
            original
                .call(move |db| db.execute("VACUUM INTO ?", [destination]))
                .await?;
            original.close().await?;
            staged.persist_noclobber(&db_path)?;
        }
        let db = Connection::open(db_path).await?;
        let legacy = data.join("entries.json");
        let initial_layout =
            std::env::var("MUSIC_LAYOUT").unwrap_or_else(|_| DEFAULT_LAYOUT.into());
        db.call_raw(move |db| -> Result<()> {
            db.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE IF NOT EXISTS watches (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    label TEXT NOT NULL,
                    url TEXT NOT NULL,
                    enabled INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    phase TEXT NOT NULL,
                    revision INTEGER NOT NULL DEFAULT 0,
                    next_scan INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE INDEX IF NOT EXISTS watches_due ON watches(next_scan, id)
                    WHERE enabled = 1 AND phase <> 'running';",
            )?;
            let tx = db.transaction()?;
            let version = tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
            if version == 0 {
                match fs::read(&legacy) {
                    Ok(bytes) => {
                        let entries: BTreeMap<i64, OldWatch> = serde_json::from_slice(&bytes)
                            .with_context(|| format!("Read {}", legacy.display()))?;
                        for (id, watch) in entries {
                            let phase = if watch.enabled { "queued" } else { "paused" };
                            tx.execute(
                                "INSERT INTO watches(id, label, url, enabled, status, phase)
                                 VALUES (?, ?, ?, ?, ?, ?)",
                                params![
                                    id,
                                    watch.label,
                                    watch.url,
                                    watch.enabled,
                                    watch.status,
                                    phase
                                ],
                            )?;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| format!("Read {}", legacy.display()));
                    }
                }
            }
            if version < 2 {
                tx.execute("ALTER TABLE watches ADD COLUMN source_name TEXT", [])?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            if version < 3 {
                tx.execute_batch(
                    "ALTER TABLE watches ADD COLUMN new_only INTEGER NOT NULL DEFAULT 0;
                     ALTER TABLE watches ADD COLUMN baseline TEXT;
                     ALTER TABLE watches ADD COLUMN synced_songs INTEGER NOT NULL DEFAULT 0;
                     ALTER TABLE watches ADD COLUMN synced_albums INTEGER NOT NULL DEFAULT 0;
                     CREATE TABLE download_settings (
                         id INTEGER PRIMARY KEY CHECK (id=1),
                         format TEXT NOT NULL,
                         layout TEXT NOT NULL
                     );",
                )?;
                let settings = DownloadSettings::new("mp3", initial_layout)?;
                tx.execute(
                    "INSERT INTO download_settings VALUES (1, ?, ?)",
                    params![settings.format.extension(), settings.layout],
                )?;
                tx.pragma_update(None, "user_version", 3)?;
            }
            tx.execute(
                "UPDATE watches SET phase='queued', status='Queued after restart', next_scan=0
                 WHERE phase='running'",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await??;
        Ok(Self(db))
    }

    pub async fn download_settings(&self) -> Result<DownloadSettings> {
        let (format, layout): (String, String) = self
            .0
            .call(|db| {
                db.query_row(
                    "SELECT format, layout FROM download_settings WHERE id=1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await?;
        DownloadSettings::new(&format, layout)
    }

    pub async fn save_download_settings(&self, settings: DownloadSettings) -> Result<()> {
        self.0
            .call(move |db| {
                db.execute(
                    "UPDATE download_settings SET format=?, layout=? WHERE id=1",
                    params![settings.format.extension(), settings.layout],
                )
            })
            .await?;
        Ok(())
    }

    pub async fn page(&self, after: i64) -> Result<Vec<Watch>> {
        Ok(self
            .0
            .call(move |db| -> tokio_rusqlite::rusqlite::Result<_> {
                db.prepare(&format!(
                    "SELECT {COLUMNS}, NULL FROM watches WHERE id > ? ORDER BY id LIMIT ?"
                ))?
                .query_map(params![after, PAGE_SIZE + 1], row)?
                .collect::<Result<Vec<_>, _>>()
            })
            .await?)
    }

    pub async fn watch(&self, id: i64) -> Result<Option<Watch>> {
        Ok(self
            .0
            .call(move |db| {
                db.query_row(
                    &format!("SELECT {COLUMNS}, NULL FROM watches WHERE id=?"),
                    [id],
                    row,
                )
                .optional()
            })
            .await?)
    }

    pub async fn save(
        &self,
        id: Option<i64>,
        label: String,
        url: String,
        enabled: bool,
        new_only: bool,
    ) -> Result<bool> {
        let (phase, status) = if enabled {
            ("queued", "Queued")
        } else {
            ("paused", "Paused")
        };
        let changed = self.0.call(move |db| -> tokio_rusqlite::rusqlite::Result<_> {
            match id {
                Some(id) => db.execute(
                    "UPDATE watches SET source_name=CASE WHEN url=?1 THEN source_name END,
                     baseline=CASE WHEN url=?1 THEN baseline END,
                     synced_songs=CASE WHEN url=?1 THEN synced_songs ELSE 0 END,
                     synced_albums=CASE WHEN url=?1 THEN synced_albums ELSE 0 END,
                     label=?, url=?, enabled=?, status=?, phase=?,
                     revision=revision+1, next_scan=0 WHERE id=?",
                    params![url, label, url, enabled, status, phase, id],
                ),
                None => db.execute(
                    "INSERT INTO watches(label, url, enabled, status, phase, new_only) VALUES (?, ?, ?, ?, ?, ?)",
                    params![label, url, enabled, status, phase, new_only],
                ),
            }
        }).await?;
        Ok(changed > 0)
    }

    pub async fn remove(&self, id: i64) -> Result<bool> {
        let changed = self
            .0
            .call(move |db| db.execute("DELETE FROM watches WHERE id=?", [id]))
            .await?;
        Ok(changed > 0)
    }

    pub async fn claim(&self) -> Result<Option<Watch>> {
        Ok(self
            .0
            .call(move |db| -> tokio_rusqlite::rusqlite::Result<_> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let watch = tx
                    .query_row(
                        &format!(
                            "SELECT {COLUMNS}, baseline FROM watches
                          WHERE enabled=1 AND phase <> 'running' AND next_scan <= ?
                          ORDER BY next_scan, id LIMIT 1"
                        ),
                        [now()],
                        row,
                    )
                    .optional()?;
                if let Some(watch) = &watch {
                    tx.execute(
                        "UPDATE watches SET phase='running', status='Scanning…' WHERE id=?",
                        [watch.id],
                    )?;
                }
                tx.commit()?;
                Ok(watch)
            })
            .await?)
    }

    pub async fn finish(&self, watch: Watch, result: ScanResult, delay: i64) -> Result<()> {
        let phase = if result.success { "complete" } else { "error" };
        let (songs, albums) = result.counts.unzip();
        self.0
            .call(move |db| {
                db.execute(
                    "UPDATE watches SET status=?, phase=?, next_scan=?, source_name=coalesce(?, source_name),
                        baseline=coalesce(?, baseline), synced_songs=coalesce(?, synced_songs),
                        synced_albums=coalesce(?, synced_albums)
                 WHERE id=? AND revision=? AND phase='running'",
                    params![
                        result.status,
                        phase,
                        now().saturating_add(delay),
                        result.source_name,
                        result.baseline,
                        songs,
                        albums,
                        watch.id,
                        watch.revision
                    ],
                )
            })
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn imports_the_legacy_watchlist_once_and_ignores_stale_results() -> Result<()> {
        let data = tempfile::tempdir()?;
        fs::write(
            data.path().join("entries.json"),
            r#"{"3":{"label":"Legacy","url":"https://music.youtube.com/@Chenomio","enabled":true,"status":"Previous scan"}}"#,
        )?;
        let store = Store::open(data.path()).await?;
        let original = store.claim().await?.context("migrated watch")?;
        assert_eq!(original.id, 3);
        assert_eq!(original.status, "Previous scan");
        assert!(store.claim().await?.is_none());
        store
            .save(
                Some(3),
                "Updated".into(),
                original.url.clone(),
                false,
                false,
            )
            .await?;
        store
            .finish(
                original,
                ScanResult {
                    status: "Stale result".into(),
                    success: true,
                    source_name: None,
                    baseline: Some("stale".into()),
                    counts: Some((8, 1)),
                },
                3600,
            )
            .await?;
        let watches = Store::open(data.path()).await?.page(0).await?;
        assert_eq!(watches.len(), 1);
        assert_eq!(watches[0].status, "Paused");
        assert_eq!(watches[0].label, "Updated");
        assert!(watches[0].baseline.is_none());
        assert_eq!(watches[0].synced_songs, 0);
        Ok(())
    }
}
