mod tracks;

pub(crate) use tracks::{AUTOMATIC_DOWNLOADING, AUTOMATIC_QUEUED, DownloadTrack, WatchTrack};

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::{
    catalog::source::Source,
    settings::{DEFAULT_LAYOUT, DownloadSettings, SidecarSettings},
};
use tokio_rusqlite::{
    Connection,
    rusqlite::{OptionalExtension, Row, TransactionBehavior, params},
};

pub(crate) const PAGE_SIZE: i64 = 24;
const COLUMNS: &str = "id, label, url, enabled, status, phase, revision, source_name, new_only, total_songs, total_albums, artwork";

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
    pub artwork: Option<String>,
    pub new_only: bool,
    pub baseline: Option<String>,
    pub total_songs: Option<i64>,
    pub total_albums: Option<i64>,
    pub count_only: bool,
}

#[derive(Clone)]
pub(crate) struct ScanResult {
    pub status: String,
    pub success: bool,
    pub source_name: Option<String>,
    pub artwork: Option<String>,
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
        artwork: row.get(11)?,
        baseline: row.get(12)?,
        total_songs: row.get(9)?,
        total_albums: row.get(10)?,
        count_only: row.get(13)?,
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
                 PRAGMA foreign_keys = ON;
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
            if version < 4 {
                tx.execute_batch(
                    "ALTER TABLE watches ADD COLUMN total_songs INTEGER;
                     ALTER TABLE watches ADD COLUMN total_albums INTEGER;
                     CREATE INDEX watches_totals_pending ON watches(next_scan, id)
                         WHERE enabled=1 AND phase='complete' AND total_songs IS NULL;",
                )?;
                tx.pragma_update(None, "user_version", 4)?;
            }
            if version < 5 {
                tx.execute_batch(
                    "ALTER TABLE download_settings ADD COLUMN cover INTEGER NOT NULL DEFAULT 1;
                     ALTER TABLE download_settings ADD COLUMN lyrics INTEGER NOT NULL DEFAULT 1;",
                )?;
                tx.pragma_update(None, "user_version", 5)?;
            }
            if version < 6 {
                tracks::migrate(&tx)?;
                tx.pragma_update(None, "user_version", 6)?;
            }
            if version < 7 {
                tx.execute_batch(
                    "ALTER TABLE watches ADD COLUMN artwork TEXT;
                     UPDATE watches SET catalog_ready=0;",
                )?;
                tx.pragma_update(None, "user_version", 7)?;
            }
            tx.execute("UPDATE watch_tracks SET job=CASE WHEN job=2 THEN 1 ELSE 0 END WHERE job IN (2, ?1, ?2)", [AUTOMATIC_QUEUED, AUTOMATIC_DOWNLOADING])?;
            tx.execute(
                "UPDATE watches SET phase=CASE WHEN enabled=1 THEN 'queued' ELSE 'paused' END,
                    status=CASE WHEN enabled=1 THEN 'Queued after restart' ELSE 'Paused' END, next_scan=0
                 WHERE phase='running'",
                [],
            )?;
            if version < 8 {
                tx.execute_batch("CREATE INDEX installed_tracks_path ON installed_tracks(path);")?;
                tx.pragma_update(None, "user_version", 8)?;
            }
            if version < 9 {
                tx.execute_batch("CREATE INDEX watch_tracks_automatic_queue ON watch_tracks(watch_id, id) WHERE job=3;")?;
                tx.pragma_update(None, "user_version", 9)?;
            }
            if version < 10 {
                let legacy = tx.prepare(
                    "SELECT id, url FROM watches WHERE EXISTS (
                        SELECT 1 FROM watch_tracks t WHERE t.watch_id=watches.id
                        AND json_extract(t.payload,'$.album.release.id') IS NULL
                    )",
                )?.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
                    .collect::<tokio_rusqlite::rusqlite::Result<Vec<_>>>()?;
                for (id, url) in legacy {
                    if matches!(Source::parse(&url), Ok(Source::Artist(_) | Source::Handle(_))) {
                        tx.execute(
                            "UPDATE watches SET catalog_ready=0,
                                next_scan=CASE WHEN enabled=0 THEN 0 ELSE next_scan END WHERE id=?",
                            [id],
                        )?;
                    }
                }
                tx.pragma_update(None, "user_version", 10)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await??;
        Ok(Self(db))
    }

    pub async fn download_settings(&self) -> Result<DownloadSettings> {
        let (format, layout, cover, lyrics): (String, String, bool, bool) = self
            .0
            .call(|db| {
                db.query_row(
                    "SELECT format, layout, cover, lyrics FROM download_settings WHERE id=1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
            })
            .await?;
        let mut settings = DownloadSettings::new(&format, layout)?;
        settings.sidecars = SidecarSettings { cover, lyrics };
        Ok(settings)
    }

    pub async fn save_download_settings(&self, settings: DownloadSettings) -> Result<()> {
        self.0
            .call(move |db| {
                db.execute(
                    "UPDATE download_settings SET format=?, layout=?, cover=?, lyrics=? WHERE id=1",
                    params![
                        settings.format.extension(),
                        settings.layout,
                        settings.sidecars.cover,
                        settings.sidecars.lyrics
                    ],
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
                    "SELECT {COLUMNS}, NULL, 0 FROM watches WHERE id > ? ORDER BY id LIMIT ?"
                ))?
                .query_map(params![after, PAGE_SIZE + 1], row)?
                .collect::<Result<Vec<_>, _>>()
            })
            .await?)
    }

    pub async fn watches(&self) -> Result<Vec<Watch>> {
        Ok(self
            .0
            .call(|db| -> tokio_rusqlite::rusqlite::Result<_> {
                db.prepare(&format!(
                    "SELECT {COLUMNS}, NULL, 0 FROM watches ORDER BY id"
                ))?
                .query_map([], row)?
                .collect()
            })
            .await?)
    }

    pub async fn watch(&self, id: i64) -> Result<Option<Watch>> {
        Ok(self
            .0
            .call(move |db| {
                db.query_row(
                    &format!("SELECT {COLUMNS}, NULL, 0 FROM watches WHERE id=?"),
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
                Some(id) => {
                    let tx = db.transaction()?;
                    tx.execute("DELETE FROM watch_tracks WHERE watch_id=? AND EXISTS(SELECT 1 FROM watches WHERE id=? AND url<>?)",
                        params![id, id, url])?;
                    let changed = tx.execute(
                    "UPDATE watches SET source_name=CASE WHEN url=?1 THEN source_name END,
                     baseline=CASE WHEN url=?1 THEN baseline END,
                     artwork=CASE WHEN url=?1 THEN artwork END,
                     catalog_ready=CASE WHEN url=?1 THEN catalog_ready ELSE 0 END,
                     total_songs=CASE WHEN url=?1 THEN total_songs END,
                     total_albums=CASE WHEN url=?1 THEN total_albums END,
                     label=?, url=?, enabled=?, status=?, phase=?,
                     revision=revision+1, next_scan=0 WHERE id=?",
                    params![url, label, url, enabled, status, phase, id],
                    )?;
                    tx.commit()?;
                    Ok(changed)
                }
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
                            "SELECT {COLUMNS}, baseline, (enabled=0 OR next_scan > ?1) FROM watches
                          WHERE (enabled=1 AND phase <> 'running'
                            AND (next_scan <= ?1 OR (phase='complete' AND (total_songs IS NULL OR catalog_ready=0))))
                            OR (enabled=0 AND phase='paused' AND catalog_ready=0 AND next_scan <= ?1)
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
        let phase = if !watch.enabled {
            "paused"
        } else if result.success {
            "complete"
        } else {
            "error"
        };
        let (songs, albums) = result.counts.unzip();
        self.0
            .call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
                let tx = db.transaction()?;
                tx.execute(
                    "UPDATE watch_tracks SET job=0 WHERE watch_id=?1 AND job IN (?2, ?3)",
                    params![watch.id, AUTOMATIC_QUEUED, AUTOMATIC_DOWNLOADING],
                )?;
                tx.execute(
                    "UPDATE watches SET status=?, phase=?, next_scan=CASE WHEN ? THEN next_scan ELSE ? END,
                        source_name=coalesce(?, source_name), baseline=coalesce(?, baseline),
                        artwork=coalesce(?, artwork),
                        total_songs=coalesce(?, total_songs), total_albums=coalesce(?, total_albums)
                 WHERE id=? AND revision=? AND phase='running'",
                    params![
                        result.status,
                        phase,
                        watch.enabled && watch.count_only,
                        now().saturating_add(delay),
                        result.source_name,
                        result.baseline,
                        result.artwork,
                        songs,
                        albums,
                        watch.id,
                        watch.revision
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
    async fn schedules_release_metadata_refresh_for_legacy_artist_watches() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path()).await?;
        store.0.call(|db| {
            db.execute_batch(
                "PRAGMA user_version=9;
                 INSERT INTO watches(id,label,url,enabled,status,phase,catalog_ready,next_scan)
                 VALUES
                     (1,'Old artist','https://music.youtube.com/@Chenomio',1,'Ready','complete',1,9999999999),
                     (2,'Paused artist','https://music.youtube.com/@paused',0,'Paused','paused',1,9999999999),
                     (3,'Old album','https://music.youtube.com/browse/MPREb123456789',0,'Paused','paused',1,9999999999),
                     (4,'Updated artist','https://music.youtube.com/@updated',1,'Ready','complete',1,9999999999);
                 INSERT INTO watch_tracks(watch_id,track_key,title,album,position,available,payload)
                 SELECT id,'track','Song','Release',1,1,CASE WHEN id=4
                     THEN json_object('album',json_object('release',json_object('id','release-id')))
                     ELSE '{}' END FROM watches;
                 UPDATE watches SET total_songs=1, total_albums=1;",
            )
        }).await?;
        drop(store);

        let reopened = Store::open(data.path()).await?;
        let paused = reopened.claim().await?.context("paused metadata refresh")?;
        assert_eq!(paused.id, 2);
        assert!(paused.count_only);
        let active = reopened.claim().await?.context("active metadata refresh")?;
        assert_eq!(active.id, 1);
        assert!(active.count_only);
        assert!(reopened.claim().await?.is_none());
        assert_eq!(reopened.tracks(1, true).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn refreshes_missing_totals_without_rescheduling_downloads() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path()).await?;
        store
            .save(
                None,
                "Artist".into(),
                "https://music.youtube.com/@Chenomio".into(),
                true,
                false,
            )
            .await?;
        let first = store.claim().await?.context("watch to scan")?;
        assert!(!first.count_only);
        store
            .finish(
                first,
                ScanResult {
                    status: "Previous download result".into(),
                    success: true,
                    source_name: None,
                    artwork: None,
                    baseline: None,
                    counts: None,
                },
                3600,
            )
            .await?;
        let scheduled: i64 = store
            .0
            .call(|db| {
                db.query_row("SELECT next_scan FROM watches WHERE id=1", [], |row| {
                    row.get(0)
                })
            })
            .await?;

        let count = store.claim().await?.context("catalog totals refresh")?;
        assert!(count.count_only);
        store
            .catalog_complete(&count, std::collections::HashSet::new())
            .await?;
        assert_eq!(store.watch(1).await?.unwrap().phase, "running");
        store
            .finish(
                count,
                ScanResult {
                    status: "Previous download result".into(),
                    success: true,
                    source_name: None,
                    artwork: None,
                    baseline: None,
                    counts: Some((10, 10)),
                },
                60,
            )
            .await?;
        let watch = store.watch(1).await?.unwrap();
        assert_eq!(
            (watch.total_songs, watch.total_albums),
            (Some(10), Some(10))
        );
        assert_eq!(watch.phase, "complete");
        assert_eq!(
            store
                .0
                .call(|db| db
                    .query_row("SELECT next_scan FROM watches WHERE id=1", [], |row| row
                        .get::<_, i64>(0)))
                .await?,
            scheduled
        );
        assert!(store.claim().await?.is_none());
        Ok(())
    }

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
                    artwork: None,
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
        assert_eq!(watches[0].total_songs, None);
        Ok(())
    }
}
