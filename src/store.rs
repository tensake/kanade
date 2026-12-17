mod auth;
mod doctor;
mod metrics;
mod navidrome;
pub(crate) mod recommendations;
mod tracks;
mod usage;

pub(crate) use auth::SESSION_SECONDS;
pub(crate) use doctor::SidecarRetries;
pub(crate) use tracks::{AUTOMATIC_DOWNLOADING, AUTOMATIC_QUEUED, DownloadTrack, WatchTrack};
pub(crate) use usage::StorageTotals;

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
    settings::{AudioFormat, DEFAULT_LAYOUT, DownloadSettings, SidecarSettings},
};
use tokio_rusqlite::{
    Connection,
    rusqlite::{OpenFlags, OptionalExtension, Row, TransactionBehavior, params},
};

pub(crate) const PAGE_SIZE: i64 = 24;
pub(crate) const DEFAULT_INTERVAL_MINUTES: u32 = 24 * 60;
const COLUMNS: &str = "id, label, url, enabled, status, phase, revision, source_name, new_only, total_songs, total_albums, artwork, interval_minutes, last_played, preview";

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
    pub preview: bool,
    pub interval_minutes: u32,
    pub last_played: i64,
}

impl Watch {
    pub fn display_name(&self) -> String {
        if let Some(name) = &self.source_name {
            return name.clone();
        }
        if !self.label.is_empty() {
            return self.label.clone();
        }
        match Source::parse(&self.url) {
            Ok(Source::Handle(url)) => url.rsplit('/').next().unwrap_or("Artist").to_owned(),
            Ok(Source::Artist(_)) => "Artist channel".into(),
            _ => "Album release".into(),
        }
    }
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
        interval_minutes: row.get(12)?,
        last_played: row.get(13)?,
        baseline: row.get(15)?,
        total_songs: row.get(9)?,
        total_albums: row.get(10)?,
        count_only: row.get(16)?,
        preview: row.get(14)?,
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
        let db_path = data.join("kanade.sqlite3");
        if !db_path.try_exists()? {
            // Audio Audit itself copied Release Watch's database when upgrading, so
            // both names can coexist. The newer name is its active database.
            for name in ["audio-audit.sqlite3", "release-watch.sqlite3"] {
                let old_db = data.join(name);
                if !old_db.try_exists()? {
                    continue;
                }
                let staged = tempfile::NamedTempFile::new_in(data)?;
                let destination = staged
                    .path()
                    .to_str()
                    .context("Invalid database path")?
                    .to_owned();
                let original =
                    Connection::open_with_flags(&old_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .await
                        .with_context(|| format!("Open legacy database {}", old_db.display()))?;
                original
                    .call(move |db| db.execute("VACUUM INTO ?", [destination]))
                    .await
                    .with_context(|| format!("Copy legacy database {}", old_db.display()))?;
                original.close().await?;
                staged.persist_noclobber(&db_path)?;
                break;
            }
        }
        #[cfg(unix)]
        {
            use std::{
                fs::OpenOptions,
                os::unix::fs::{OpenOptionsExt, PermissionsExt},
            };

            OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .open(&db_path)?;
            for path in [
                &db_path,
                &data.join("kanade.sqlite3-wal"),
                &data.join("kanade.sqlite3-shm"),
            ] {
                match fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("Restrict access to {}", path.display()));
                    }
                }
            }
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
                let settings = DownloadSettings::new(AudioFormat::default().extension(), initial_layout)?;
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
            if version < 11 {
                tx.execute_batch(&format!(
                    "ALTER TABLE watches ADD COLUMN interval_minutes INTEGER NOT NULL
                     DEFAULT {DEFAULT_INTERVAL_MINUTES} CHECK(interval_minutes BETWEEN 1 AND 4294967295);"
                ))?;
                tx.pragma_update(None, "user_version", 11)?;
            }
            if version < 12 {
                tx.execute_batch(
                    "CREATE TABLE doctor_sidecar_retries (
                        path BLOB PRIMARY KEY,
                        stamp BLOB NOT NULL,
                        cover_until INTEGER NOT NULL,
                        lyrics_until INTEGER NOT NULL
                    );",
                )?;
                tx.pragma_update(None, "user_version", 12)?;
            }
            if version < 13 {
                tx.execute_batch(
                    "CREATE TABLE library_storage_history (
                        day INTEGER PRIMARY KEY,
                        bytes INTEGER NOT NULL CHECK(bytes >= 0),
                        songs INTEGER NOT NULL CHECK(songs >= 0)
                    );",
                )?;
                tx.pragma_update(None, "user_version", 13)?;
            }
            if version < 14 {
                tx.execute("ALTER TABLE watches ADD COLUMN last_played INTEGER NOT NULL DEFAULT 0", [])?;
                tx.pragma_update(None, "user_version", 14)?;
            }
            if version < 15 {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS artist_metrics (
                        url TEXT PRIMARY KEY,
                        monthly_audience TEXT,
                        subscribers TEXT,
                        expires_at INTEGER NOT NULL
                    );",
                )?;
                tx.pragma_update(None, "user_version", 15)?;
            }
            if version < 16 {
                tx.execute_batch(
                    "CREATE TABLE account (
                        id INTEGER PRIMARY KEY CHECK(id=1),
                        username TEXT NOT NULL,
                        password_hash TEXT NOT NULL
                     );
                     CREATE TABLE account_sessions (
                        token BLOB PRIMARY KEY,
                        expires_at INTEGER NOT NULL,
                        recovery INTEGER NOT NULL
                     );
                     CREATE TABLE navidrome_settings (
                        id INTEGER PRIMARY KEY CHECK(id=1),
                        url TEXT NOT NULL,
                        username TEXT NOT NULL,
                        password TEXT NOT NULL,
                        path_prefix TEXT NOT NULL,
                        report_playback INTEGER NOT NULL
                     );
                     ALTER TABLE watches ADD COLUMN manual_scan INTEGER NOT NULL DEFAULT 0;"
                )?;
                tx.pragma_update(None, "user_version", 16)?;
            }
            if version < 17 { recommendations::migrate(&tx)?; tx.pragma_update(None,"user_version",17)?; }
            if version < 18 {
                recommendations::migrate_trials(&tx)?;
                tx.pragma_update(None, "user_version", 18)?;
            }
            if version < 19 {
                tx.execute(
                    "UPDATE rec_generations SET data=replace(data, ?1, ?2)
                     WHERE id IN (SELECT generation FROM rec_jobs)",
                    [r#""acquisition":"Exact download unavailable""#, r#""acquisition":"Pending""#],
                )?;
                tx.pragma_update(None, "user_version", 19)?;
            }
            if version < 20 {
                tx.execute_batch(
                    "ALTER TABLE watches ADD COLUMN preview INTEGER NOT NULL DEFAULT 0;
                     CREATE UNIQUE INDEX catalog_preview_url ON watches(url) WHERE preview=1;",
                )?;
                tx.pragma_update(None, "user_version", 20)?;
            }
            tx.execute("DELETE FROM account_sessions WHERE recovery=1 OR expires_at<=unixepoch()", [])?;
            tx.execute("UPDATE watches SET manual_scan=1 WHERE manual_scan>1", [])?;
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
                    "SELECT {COLUMNS}, NULL, 0 FROM watches WHERE preview=0 AND id > ? ORDER BY id LIMIT ?"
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
                    "SELECT {COLUMNS}, NULL, 0 FROM watches WHERE preview=0 ORDER BY id"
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

    pub async fn watch_by_url(&self, url: String) -> Result<Option<i64>> {
        Ok(self
            .0
            .call(move |db| {
                db.query_row(
                    "SELECT id FROM watches WHERE url=? ORDER BY preview, id LIMIT 1",
                    [url],
                    |row| row.get(0),
                )
                .optional()
            })
            .await?)
    }

    pub async fn watched_artist(&self, channel: String, name: String) -> Result<Option<i64>> {
        if name.trim().is_empty() {
            return Ok(None);
        }
        Ok(self
            .0
            .call(move |db| {
                db.query_row(
                    "SELECT w.id FROM watches w
                 WHERE w.preview=0 AND w.url LIKE 'https://music.youtube.com/@%'
                   AND coalesce(w.source_name, w.label)=?1 COLLATE NOCASE
                   AND EXISTS (
                       SELECT 1 FROM watch_tracks t
                       WHERE t.watch_id=w.id AND (
                         json_extract(t.payload, '$.album.artists[0].id')=?2
                         OR json_extract(t.payload, '$.artists[0].id')=?2
                       )
                   )
                 ORDER BY w.id LIMIT 1",
                    params![name, channel],
                    |row| row.get(0),
                )
                .optional()
            })
            .await?)
    }

    pub async fn fetch_preview(
        &self,
        url: String,
        label: String,
        artwork: Option<String>,
    ) -> Result<i64> {
        Ok(self
            .0
            .call(move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let id = tx
                    .query_row(
                        "SELECT id FROM watches WHERE url=? ORDER BY preview, id LIMIT 1",
                        [&url],
                        |row| row.get(0),
                    )
                    .optional()?;
                let id = if let Some(id) = id {
                    tx.execute(
                        "UPDATE watches SET manual_scan=1, status='Fetch queued'
                     WHERE id=? AND preview=1 AND phase<>'running'",
                        [id],
                    )?;
                    id
                } else {
                    tx.execute(
                    "INSERT INTO watches(label,url,artwork,enabled,status,phase,preview,manual_scan)
                     VALUES (?,?,?,0,'Fetch queued','paused',1,1)",
                    params![label, url, artwork],
                )?;
                    tx.last_insert_rowid()
                };
                tx.commit()?;
                Ok::<_, tokio_rusqlite::rusqlite::Error>(id)
            })
            .await?)
    }

    pub async fn record_watch_playback(&self, path: &Path) -> Result<bool> {
        let Some(path) = path.to_str().map(str::to_owned) else {
            return Ok(false);
        };
        let updated = self
            .0
            .call(move |db| {
                db.execute(
                "UPDATE watches SET last_played=(SELECT coalesce(max(last_played),0)+1 FROM watches)
                 WHERE id IN (SELECT t.watch_id FROM installed_tracks i
                              JOIN watch_tracks t USING(track_key) WHERE i.path=?1)",
                [path],
            )
            })
            .await?;
        Ok(updated != 0)
    }

    pub async fn save(
        &self,
        id: Option<i64>,
        label: String,
        url: String,
        enabled: bool,
        new_only: bool,
        interval_minutes: Option<u32>,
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
                    let rescheduled = tx.execute(
                        "UPDATE watches SET label=?1,
                            next_scan=CASE
                                WHEN (phase IN ('complete', 'error') AND next_scan>0)
                                    OR (phase='running' AND next_scan>unixepoch())
                                THEN max(0,next_scan+60*(?2-interval_minutes))
                                ELSE next_scan END,
                            interval_minutes=?2
                         WHERE id=?3 AND url=?4 AND enabled=?5 AND interval_minutes<>?2",
                        params![label, interval_minutes, id, url, enabled],
                    )?;
                    if rescheduled != 0 {
                        tx.commit()?;
                        return Ok(rescheduled);
                    }
                    tx.execute("DELETE FROM watch_tracks WHERE watch_id=? AND EXISTS(SELECT 1 FROM watches WHERE id=? AND url<>?)",
                        params![id, id, url])?;
                    let changed = tx.execute(
                    "UPDATE watches SET source_name=CASE WHEN url=?1 THEN source_name END,
                     baseline=CASE WHEN url=?1 THEN baseline END,
                     artwork=CASE WHEN url=?1 THEN artwork END,
                     catalog_ready=CASE WHEN url=?1 THEN catalog_ready ELSE 0 END,
                     total_songs=CASE WHEN url=?1 THEN total_songs END,
                     total_albums=CASE WHEN url=?1 THEN total_albums END,
                     last_played=CASE WHEN url=?1 THEN last_played ELSE 0 END,
                     label=?, url=?, enabled=?, status=?, phase=?,
                     revision=revision+1, manual_scan=manual_scan&1, next_scan=0, interval_minutes=coalesce(?,interval_minutes) WHERE id=?",
                    params![url, label, url, enabled, status, phase, interval_minutes, id],
                    )?;
                    tx.commit()?;
                    Ok(changed)
                }
                None => {
                    let changed = db.execute(
                        "UPDATE watches SET preview=0, label=?1, enabled=?3, status=?4,
                         phase=?5, new_only=?6, interval_minutes=?7, next_scan=0,
                         manual_scan=0, revision=revision+1 WHERE url=?2 AND preview=1",
                        params![label, url, enabled, status, phase, new_only, interval_minutes.unwrap_or(DEFAULT_INTERVAL_MINUTES)],
                    )?;
                    if changed != 0 {
                        return Ok(changed);
                    }
                    db.execute(
                        "INSERT INTO watches(label, url, enabled, status, phase, new_only, interval_minutes) VALUES (?, ?, ?, ?, ?, ?, ?)",
                        params![label, url, enabled, status, phase, new_only, interval_minutes.unwrap_or(DEFAULT_INTERVAL_MINUTES)],
                    )
                },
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

    pub async fn rescan(&self, id: i64) -> Result<bool> {
        Ok(self
            .0
            .call(move |db| {
                db.execute(
                    "UPDATE watches SET manual_scan=manual_scan|1,
                status=CASE WHEN phase='running' THEN status ELSE 'Rescan queued' END
             WHERE id=?",
                    [id],
                )
            })
            .await?
            != 0)
    }

    pub async fn claim(&self) -> Result<Option<Watch>> {
        Ok(self
            .0
            .call(move |db| -> tokio_rusqlite::rusqlite::Result<_> {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let watch = tx
                    .query_row(
                        &format!(
                            "SELECT {COLUMNS}, baseline, (enabled=0 OR (manual_scan=0 AND next_scan > ?1)) FROM watches
                          WHERE (manual_scan=1 AND phase <> 'running') OR (enabled=1 AND phase <> 'running'
                            AND (next_scan <= ?1 OR (phase='complete' AND (total_songs IS NULL OR catalog_ready=0))))
                            OR (preview=0 AND enabled=0 AND phase='paused' AND catalog_ready=0 AND next_scan <= ?1)
                          ORDER BY (manual_scan=1) DESC, next_scan, id LIMIT 1"
                        ),
                        [now()],
                        row,
                    )
                    .optional()?;
                if let Some(watch) = &watch {
                    tx.execute(
                        "UPDATE watches SET phase='running', status='Scanning…',
                            manual_scan=CASE WHEN manual_scan=1 THEN 2 ELSE 0 END WHERE id=?",
                        [watch.id],
                    )?;
                }
                tx.commit()?;
                Ok(watch)
            })
            .await?)
    }

    pub async fn finish(&self, watch: Watch, result: ScanResult) -> Result<()> {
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
                    "UPDATE watches SET status=CASE WHEN (manual_scan&1)=1 THEN 'Rescan queued' ELSE ? END,
                            phase=?, manual_scan=manual_scan&1, next_scan=CASE WHEN ? THEN next_scan
                            ELSE unixepoch()+interval_minutes*60 END,
                        source_name=coalesce(?, source_name), baseline=coalesce(?, baseline),
                        artwork=coalesce(?, artwork),
                        total_songs=coalesce(?, total_songs), total_albums=coalesce(?, total_albums)
                 WHERE id=? AND revision=? AND phase='running'",
                    params![
                        result.status,
                        phase,
                        watch.enabled && watch.count_only,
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

    fn legacy_audio_audit_fixture(path: &Path, label: &str) -> Result<Vec<u8>> {
        let db = tokio_rusqlite::rusqlite::Connection::open(path)?;
        db.execute_batch(include_str!(
            "../tests/fixtures/audio-audit-v0.4.2-schema.sql"
        ))?;
        db.execute(
            "INSERT INTO watches (id, label, url, enabled, status, phase, interval_minutes)
             VALUES (1, ?1, 'https://music.youtube.com/@FixtureMusic', 0, 'Paused', 'paused', 90)",
            [label],
        )?;
        db.execute(
            "INSERT INTO download_settings (id, format, layout, cover, lyrics)
             VALUES (1, 'flac', '{artist}/{song}', 0, 1)",
            [],
        )?;
        db.close().map_err(|(_, error)| error)?;
        Ok(fs::read(path)?)
    }

    #[tokio::test]
    async fn copies_the_audio_audit_database_without_mutating_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let audio_audit = dir.path().join("audio-audit.sqlite3");
        let audio_audit_bytes = legacy_audio_audit_fixture(&audio_audit, "Fixture watch")?;
        let store = Store::open(dir.path()).await?;
        let watch = store
            .watch(1)
            .await?
            .context("Migrated Audio Audit watch")?;
        assert_eq!(watch.label, "Fixture watch");
        assert_eq!(watch.interval_minutes, 90);
        assert!(!watch.enabled);

        let settings = store.download_settings().await?;
        assert!(settings.format == AudioFormat::Flac);
        assert_eq!(settings.layout, "{artist}/{song}");
        assert!(!settings.sidecars.cover && settings.sidecars.lyrics);
        assert_eq!(fs::read(&audio_audit)?, audio_audit_bytes);

        store
            .save(
                Some(1),
                "Changed in Kanade".into(),
                watch.url,
                false,
                false,
                None,
            )
            .await?;
        drop(store);
        let store = Store::open(dir.path()).await?;
        assert_eq!(store.watch(1).await?.unwrap().label, "Changed in Kanade");
        assert_eq!(fs::read(audio_audit)?, audio_audit_bytes);
        Ok(())
    }

    #[tokio::test]
    async fn keeps_legacy_fallback_and_prefers_the_more_recent_brand() -> Result<()> {
        for has_audio_audit in [false, true] {
            let dir = tempfile::tempdir()?;
            let release_watch = dir.path().join("release-watch.sqlite3");
            let old_bytes = legacy_audio_audit_fixture(&release_watch, "Older watch")?;
            let audio_audit = dir.path().join("audio-audit.sqlite3");
            let new_bytes = has_audio_audit
                .then(|| legacy_audio_audit_fixture(&audio_audit, "Newer watch"))
                .transpose()?;
            let store = Store::open(dir.path()).await?;
            let expected = if has_audio_audit {
                "Newer watch"
            } else {
                "Older watch"
            };
            assert_eq!(store.watch(1).await?.unwrap().label, expected);
            assert_eq!(fs::read(release_watch)?, old_bytes);
            if let Some(bytes) = new_bytes {
                assert_eq!(fs::read(audio_audit)?, bytes);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn does_not_replace_a_corrupt_legacy_database_with_an_empty_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let legacy = dir.path().join("audio-audit.sqlite3");
        let bytes = b"intentionally invalid SQLite fixture";
        fs::write(&legacy, bytes)?;
        assert!(Store::open(dir.path()).await.is_err());
        assert!(!dir.path().join("kanade.sqlite3").exists());
        assert_eq!(fs::read(legacy)?, bytes);
        Ok(())
    }

    #[tokio::test]
    async fn original_is_the_new_default_and_explicit_formats_survive_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path()).await?;
        let settings = db.download_settings().await?;
        assert!(settings.format == AudioFormat::Original);
        db.save_download_settings(DownloadSettings::new("mp3", settings.layout)?)
            .await?;
        drop(db);
        let db = Store::open(dir.path()).await?;
        assert!(db.download_settings().await?.format == AudioFormat::Mp3);
        Ok(())
    }

    #[tokio::test]
    async fn preview_is_manual_cached_and_can_become_a_watch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path()).await?;
        let url = "https://music.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa".to_owned();
        let (first, second) = tokio::try_join!(
            store.fetch_preview(url.clone(), "Artist".into(), None),
            store.fetch_preview(url.clone(), "Artist".into(), None),
        )?;
        assert_eq!(first, second);
        assert_eq!(store.watch_by_url(url.clone()).await?, Some(first));
        assert!(store.watches().await?.is_empty());
        assert!(store.page(0).await?.is_empty());

        let scan = store.claim().await?.context("queued preview")?;
        assert!(scan.preview && scan.count_only && !scan.enabled);
        store
            .fetch_preview(url.clone(), "Artist".into(), None)
            .await?;
        store
            .finish(
                scan,
                ScanResult {
                    status: "Information cached".into(),
                    success: true,
                    source_name: Some("Full artist name".into()),
                    artwork: Some("https://example.test/cover".into()),
                    baseline: None,
                    counts: Some((8, 2)),
                },
            )
            .await?;
        assert!(store.claim().await?.is_none());
        let cached = store.watch(first).await?.context("cached artist")?;
        assert_eq!(cached.display_name(), "Full artist name");
        assert_eq!(cached.total_songs, Some(8));

        store
            .save(None, "Artist".into(), url, true, true, None)
            .await?;
        let watched = store.claim().await?.context("promoted watch")?;
        assert_eq!(watched.id, first);
        assert!(watched.enabled && watched.new_only && !watched.preview);
        assert_eq!(store.watches().await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn schedules_release_metadata_refresh_for_legacy_artist_watches() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path()).await?;
        store.0.call(|db| {
            db.execute_batch(
                "PRAGMA user_version=9;
                 ALTER TABLE watches DROP COLUMN interval_minutes;
                 ALTER TABLE watches DROP COLUMN last_played;
                 DROP TABLE doctor_sidecar_retries;
                 DROP TABLE library_storage_history;
                 DROP TABLE artist_metrics;
                 DROP TABLE account;
                 DROP TABLE account_sessions;
                 DROP TABLE navidrome_settings;
                 ALTER TABLE watches DROP COLUMN manual_scan;
                 DROP INDEX catalog_preview_url;
                 ALTER TABLE watches DROP COLUMN preview;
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
        assert_eq!(paused.interval_minutes, DEFAULT_INTERVAL_MINUTES);
        let active = reopened.claim().await?.context("active metadata refresh")?;
        assert_eq!(active.id, 1);
        assert!(active.count_only);
        assert!(reopened.claim().await?.is_none());
        assert_eq!(reopened.tracks(1, true).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn rescans_paused_watches_and_preserves_requests_made_during_a_scan() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path()).await?;
        let result = || ScanResult {
            status: "Done".into(),
            success: true,
            source_name: None,
            artwork: None,
            baseline: None,
            counts: Some((0, 0)),
        };
        store
            .save(
                None,
                "Paused".into(),
                "https://music.youtube.com/@Example".into(),
                false,
                false,
                None,
            )
            .await?;
        let initial = store.claim().await?.context("initial catalog scan")?;
        store.catalog_complete(&initial, Default::default()).await?;
        store.finish(initial, result()).await?;
        assert!(store.claim().await?.is_none());

        assert!(store.rescan(1).await?);
        let first = store.claim().await?.context("manual catalog rescan")?;
        assert!(!first.enabled && first.count_only);
        assert!(store.rescan(1).await?);
        assert!(store.claim().await?.is_none());
        store.finish(first, result()).await?;

        let second = store.claim().await?.context("queued follow-up")?;
        assert!(!second.enabled && second.count_only);
        store.finish(second, result()).await?;
        assert_eq!(
            store.watch(1).await?.context("paused watch")?.phase,
            "paused"
        );
        assert!(store.claim().await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn playback_updates_all_matching_watches_and_survives_reopening() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path()).await?;
        store.0.call(|db| {
            db.execute_batch(
                "INSERT INTO watches(id,label,url,enabled,status,phase) VALUES
                    (1,'Artist','https://music.youtube.com/@artist',0,'Paused','paused'),
                    (2,'Album','https://music.youtube.com/browse/MPREalbum',0,'Paused','paused'),
                    (3,'Other','https://music.youtube.com/@other',0,'Paused','paused');
                 INSERT INTO watch_tracks(watch_id,track_key,title,album,position,available,payload) VALUES
                    (1,'shared','Song','Album',1,1,'{}'), (2,'shared','Song','Album',1,1,'{}'),
                    (3,'other','Other','Other',1,1,'{}');
                 INSERT INTO installed_tracks(track_key,path) VALUES
                    ('shared','/music/shared.mp3'), ('other','/music/other.mp3');",
            )
        }).await?;

        assert!(
            store
                .record_watch_playback(Path::new("/music/other.mp3"))
                .await?
        );
        assert!(
            store
                .record_watch_playback(Path::new("/music/shared.mp3"))
                .await?
        );
        assert!(
            !store
                .record_watch_playback(Path::new("/music/unmatched.mp3"))
                .await?
        );
        drop(store);

        let watches = Store::open(data.path()).await?.watches().await?;
        assert_eq!(watches[0].last_played, watches[1].last_played);
        assert!(watches[0].last_played > watches[2].last_played);
        Ok(())
    }

    #[tokio::test]
    async fn interval_edits_reschedule_the_watch_and_apply_to_in_flight_scans() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path()).await?;
        let url = "https://music.youtube.com/@Example";
        store
            .save(None, "Artist".into(), url.into(), true, false, Some(60))
            .await?;
        let active = store.claim().await?.context("initial scan")?;
        assert_eq!(active.interval_minutes, 60);

        store
            .save(
                Some(active.id),
                "Artist".into(),
                url.into(),
                true,
                false,
                Some(90),
            )
            .await?;
        assert_eq!(store.watch(active.id).await?.unwrap().phase, "running");
        let start = now();
        store
            .catalog_complete(&active, std::collections::HashSet::new())
            .await?;
        store
            .finish(
                active,
                ScanResult {
                    status: "Done".into(),
                    success: true,
                    source_name: None,
                    artwork: None,
                    baseline: None,
                    counts: Some((0, 0)),
                },
            )
            .await?;
        let scheduled = store
            .0
            .call(|db| {
                db.query_row("SELECT next_scan FROM watches WHERE id=1", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .await?;
        assert!((start + 90 * 60..=now() + 90 * 60).contains(&scheduled));

        store
            .save(Some(1), "Artist".into(), url.into(), true, false, Some(180))
            .await?;
        let rescheduled = store
            .0
            .call(|db| {
                db.query_row("SELECT next_scan FROM watches WHERE id=1", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .await?;
        assert_eq!(rescheduled, scheduled + 90 * 60);
        let watch = store.watch(1).await?.unwrap();
        assert_eq!(watch.interval_minutes, 180);
        assert_eq!(watch.phase, "complete");
        assert!(store.claim().await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn failed_scans_respect_the_configured_interval() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path()).await?;
        let url = "https://music.youtube.com/@Example";
        let interval_minutes = 300 * 60;
        store
            .save(
                None,
                "Artist".into(),
                url.into(),
                true,
                false,
                Some(interval_minutes),
            )
            .await?;
        let watch = store.claim().await?.context("initial scan")?;
        let start = now();
        let status = "One track requires age verification";
        store
            .finish(
                watch,
                ScanResult {
                    status: status.into(),
                    success: false,
                    source_name: None,
                    artwork: None,
                    baseline: None,
                    counts: Some((161, 12)),
                },
            )
            .await?;

        let watch = store.watch(1).await?.context("saved watch")?;
        assert_eq!(watch.phase, "error");
        assert_eq!(watch.status, status);
        let scheduled: i64 = store
            .0
            .call(|db| {
                db.query_row("SELECT next_scan FROM watches WHERE id=1", [], |row| {
                    row.get(0)
                })
            })
            .await?;
        let interval_seconds = i64::from(interval_minutes) * 60;
        assert!((start + interval_seconds..=now() + interval_seconds).contains(&scheduled));

        store
            .save(
                Some(1),
                "Artist".into(),
                url.into(),
                true,
                false,
                Some(interval_minutes + 60),
            )
            .await?;
        let rescheduled: i64 = store
            .0
            .call(|db| {
                db.query_row("SELECT next_scan FROM watches WHERE id=1", [], |row| {
                    row.get(0)
                })
            })
            .await?;
        assert_eq!(rescheduled, scheduled + 3600);
        assert!(store.claim().await?.is_none());

        assert!(store.rescan(1).await?);
        assert!(!store.claim().await?.context("manual scan")?.count_only);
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
                None,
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
                None,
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
