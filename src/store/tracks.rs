use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio_rusqlite::rusqlite::{Connection, OptionalExtension, Row, params};

use crate::catalog::{Album, Credit, Track};

use super::{Store, Watch};

#[derive(Deserialize, Serialize)]
pub struct DownloadTrack {
    pub album: Album,
    pub track: Track,
    pub artists: Vec<Credit>,
    pub number: u32,
}

pub struct WatchTrack {
    pub id: i64,
    pub title: String,
    pub album: String,
    pub artist: Option<String>,
    pub duration: Option<u64>,
    pub thumbnail: Option<String>,
    pub cover: Option<String>,
    pub previous: bool,
    pub path: Option<PathBuf>,
    pub available: bool,
    pub job: i64,
    pub error: Option<String>,
}

fn row(row: &Row) -> tokio_rusqlite::rusqlite::Result<WatchTrack> {
    Ok(WatchTrack {
        id: row.get(0)?,
        title: row.get(1)?,
        album: row.get(2)?,
        previous: row.get(3)?,
        path: row.get::<_, Option<String>>(4)?.map(PathBuf::from),
        available: row.get(5)?,
        job: row.get(6)?,
        error: row.get(7)?,
        artist: row.get(8)?,
        duration: row.get(9)?,
        thumbnail: row.get(10)?,
        cover: row.get(11)?,
    })
}

pub(super) fn migrate(db: &Connection) -> tokio_rusqlite::rusqlite::Result<()> {
    db.execute_batch(
        "ALTER TABLE watches ADD COLUMN catalog_ready INTEGER NOT NULL DEFAULT 0;
         CREATE TABLE installed_tracks (
            track_key TEXT PRIMARY KEY,
            path TEXT
         );
         CREATE TABLE watch_tracks (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            watch_id INTEGER NOT NULL REFERENCES watches(id) ON DELETE CASCADE,
            track_key TEXT NOT NULL,
            title TEXT NOT NULL,
            album TEXT NOT NULL,
            position INTEGER NOT NULL,
            available INTEGER NOT NULL,
            payload TEXT NOT NULL,
            job INTEGER NOT NULL DEFAULT 0,
            error TEXT,
            UNIQUE(watch_id, track_key)
         );
         CREATE INDEX watch_tracks_queue ON watch_tracks(id) WHERE job=1;",
    )
}

impl Store {
    pub async fn tracks(&self, watch_id: i64, include_metadata: bool) -> Result<Vec<WatchTrack>> {
        Ok(self.0.call(move |db| {
            db.prepare("SELECT t.id,t.title,t.album,i.track_key IS NOT NULL,i.path,t.available,t.job,t.error,
                    CASE WHEN ?2 THEN json_extract(t.payload,'$.artists[0].name') END,
                    CASE WHEN ?2 THEN json_extract(t.payload,'$.track.duration') END,
                    CASE WHEN ?2 THEN coalesce(json_extract(t.payload,'$.album.thumbnail'),json_extract(t.payload,'$.album.cover')) END,
                    CASE WHEN ?2 THEN json_extract(t.payload,'$.album.cover') END
                FROM watch_tracks t LEFT JOIN installed_tracks i ON i.track_key=t.track_key
                WHERE t.watch_id=?1 ORDER BY t.album COLLATE NOCASE,t.position,t.id")?
                .query_map(params![watch_id, include_metadata], row)?.collect::<tokio_rusqlite::rusqlite::Result<_>>()
        }).await?)
    }

    pub async fn observe_track(
        &self,
        watch: &Watch,
        key: String,
        item: &DownloadTrack,
    ) -> Result<bool> {
        let (watch_id, revision) = (watch.id, watch.revision);
        let (title, album, position, available) = (
            item.track.title.clone(),
            item.album.title.clone(),
            item.number,
            item.track.available,
        );
        let payload = serde_json::to_string(item)?;
        Ok(self.0.call(move |db| {
            db.execute("INSERT INTO watch_tracks(watch_id, track_key, title, album, position, available, payload)
                SELECT ?,?,?,?,?,?,? WHERE EXISTS(SELECT 1 FROM watches WHERE id=? AND revision=?)
                ON CONFLICT(watch_id, track_key) DO UPDATE SET title=excluded.title, album=excluded.album,
                    position=excluded.position, available=excluded.available, payload=excluded.payload",
                params![watch_id, key, title, album, position, available, payload, watch_id, revision])
        }).await? != 0)
    }

    pub async fn catalog_complete(&self, watch: &Watch, seen: HashSet<String>) -> Result<()> {
        let (id, revision) = (watch.id, watch.revision);
        self.0
            .call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
                let tx = db.transaction()?;
                if tx.execute(
                    "UPDATE watches SET catalog_ready=1 WHERE id=? AND revision=?",
                    params![id, revision],
                )? == 0
                {
                    return Ok(());
                }
                let rows: Vec<(i64, String)> = tx
                    .prepare("SELECT id, track_key FROM watch_tracks WHERE watch_id=?")?
                    .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<tokio_rusqlite::rusqlite::Result<_>>()?;
                for (track_id, key) in rows {
                    if !seen.contains(&key) {
                        tx.execute("DELETE FROM watch_tracks WHERE id=?", [track_id])?;
                    }
                }
                tx.commit()
            })
            .await?;
        Ok(())
    }

    pub async fn remember_install(&self, key: &str, path: Option<&Path>) -> Result<()> {
        let key = key.to_owned();
        let path = path.and_then(Path::to_str).map(str::to_owned);
        self.0
            .call(move |db| {
                db.execute(
                    "INSERT INTO installed_tracks(track_key,path) VALUES (?,?)
            ON CONFLICT(track_key) DO UPDATE SET path=coalesce(excluded.path,path)",
                    params![key, path],
                )
            })
            .await?;
        Ok(())
    }

    pub async fn relocate(&self, old: &Path, new: &Path) -> Result<()> {
        let (Some(old), Some(new)) = (old.to_str(), new.to_str()) else {
            return Ok(());
        };
        let (old, new) = (old.to_owned(), new.to_owned());
        self.0
            .call(move |db| {
                db.execute(
                    "UPDATE installed_tracks SET path=?2 WHERE path=?1",
                    params![old, new],
                )
            })
            .await?;
        Ok(())
    }

    pub async fn metadata_for_path(&self, path: &Path) -> Result<Option<DownloadTrack>> {
        let Some(path) = path.to_str().map(str::to_owned) else {
            return Ok(None);
        };
        let payload: Option<String> =
            self.0
                .call(move |db| {
                    db.query_row(
                "SELECT t.payload FROM installed_tracks i JOIN watch_tracks t USING(track_key)
                 WHERE i.path=? ORDER BY t.id LIMIT 1",
                [path],
                |row| row.get(0),
            ).optional()
                })
                .await?;
        Ok(payload
            .map(|json| serde_json::from_str(&json))
            .transpose()?)
    }

    pub async fn installed_before(&self, key: &str) -> Result<bool> {
        let key = key.to_owned();
        Ok(self
            .0
            .call(move |db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM installed_tracks WHERE track_key=?)",
                    [key],
                    |row| row.get(0),
                )
            })
            .await?)
    }

    pub async fn queue_track(&self, watch: i64, track: i64) -> Result<bool> {
        Ok(self
            .0
            .call(move |db| {
                db.execute(
                    "UPDATE watch_tracks SET job=CASE WHEN job=2 THEN 2 ELSE 1 END, error=NULL
            WHERE id=? AND watch_id=? AND available=1",
                    params![track, watch],
                )
            })
            .await?
            != 0)
    }

    pub async fn claim_track(&self) -> Result<Option<(i64, String, String)>> {
        Ok(self
            .0
            .call(|db| {
                db.query_row(
                    "UPDATE watch_tracks SET job=2 WHERE id=(
                SELECT id FROM watch_tracks WHERE job=1 ORDER BY id LIMIT 1
            ) RETURNING id,track_key,payload",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
            })
            .await?)
    }

    pub async fn finish_track(&self, id: i64, error: Option<String>) -> Result<()> {
        self.0
            .call(move |db| {
                db.execute(
                    "UPDATE watch_tracks SET job=0, error=? WHERE id=?",
                    params![error, id],
                )
            })
            .await?;
        Ok(())
    }
}
