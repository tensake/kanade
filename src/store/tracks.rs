use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio_rusqlite::rusqlite::{Connection, OptionalExtension, Row, params};

use crate::catalog::{Album, Credit, Track};

use super::{Store, Watch};

pub(crate) const AUTOMATIC_QUEUED: i64 = 3;
pub(crate) const AUTOMATIC_DOWNLOADING: i64 = 4;

#[derive(Clone, Deserialize, Serialize)]
pub struct DownloadTrack {
    pub album: Album,
    pub track: Track,
    pub artists: Vec<Credit>,
    pub number: u32,
    #[serde(default)]
    pub top_rank: Option<usize>,
}

pub struct WatchTrack {
    pub id: i64,
    pub title: String,
    pub video: Option<String>,
    pub album: String,
    pub release_id: Option<String>,
    pub release_kind: Option<String>,
    pub release_year: Option<u16>,
    pub top_rank: Option<usize>,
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

fn is_installed(path: Option<&Path>) -> bool {
    path.is_some_and(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()))
}

impl WatchTrack {
    pub fn installed(&self) -> bool {
        is_installed(self.path.as_deref())
    }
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
        release_id: row.get(12)?,
        release_kind: row.get(13)?,
        release_year: row.get(14)?,
        top_rank: row.get(15)?,
        video: row.get(16)?,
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
                    CASE WHEN ?2 THEN json_extract(t.payload,'$.album.cover') END,
                    CASE WHEN ?2 THEN nullif(json_extract(t.payload,'$.album.release.id'),'') END,
                    CASE WHEN ?2 THEN json_extract(t.payload,'$.album.release.kind') END,
                    CASE WHEN ?2 THEN json_extract(t.payload,'$.album.release.year') END,
                    CASE WHEN ?2 THEN json_extract(t.payload,'$.top_rank') END,
                    CASE WHEN ?2 THEN json_extract(t.payload,'$.track.video') END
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
        auto_download: bool,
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
            db.execute("INSERT INTO watch_tracks(watch_id, track_key, title, album, position, available, payload, job)
                SELECT ?1,?2,?3,?4,?5,?6,?7,
                    CASE WHEN ?8 AND NOT EXISTS(SELECT 1 FROM installed_tracks WHERE track_key=?2) THEN ?9 ELSE 0 END
                WHERE EXISTS(SELECT 1 FROM watches WHERE id=?1 AND revision=?10)
                ON CONFLICT(watch_id, track_key) DO UPDATE SET title=excluded.title, album=excluded.album,
                    position=excluded.position, available=excluded.available, payload=excluded.payload,
                    job=CASE WHEN excluded.job=?9 THEN excluded.job ELSE watch_tracks.job END,
                    error=CASE WHEN excluded.job=?9 THEN NULL ELSE watch_tracks.error END",
                params![watch_id, key, title, album, position, available, payload, auto_download, AUTOMATIC_QUEUED, revision],
            )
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

    pub async fn installed_path(&self, key: String) -> Result<Option<PathBuf>> {
        let path: Option<String> = self
            .0
            .call(move |db| {
                db.query_row(
                    "SELECT path FROM installed_tracks WHERE track_key=? AND path IS NOT NULL",
                    [key],
                    |row| row.get(0),
                )
                .optional()
            })
            .await?;
        Ok(path.map(PathBuf::from))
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

    pub async fn queue_track(&self, watch: i64, track: i64) -> Result<bool> {
        Ok(self
            .0
            .call(move |db| {
                db.execute(
                    "UPDATE watch_tracks SET job=CASE WHEN job=0 THEN 1 ELSE job END,
                        error=CASE WHEN job=0 THEN NULL ELSE error END
            WHERE id=? AND watch_id=? AND available=1",
                    params![track, watch],
                )
            })
            .await?
            != 0)
    }

    pub async fn queue_watch_tracks(&self, watch: i64) -> Result<usize> {
        Ok(self.0.call(move |db| {
            let tx = db.transaction()?;
            let tracks: Vec<(i64, Option<String>)> = tx.prepare(
                "SELECT t.id, i.path FROM watch_tracks t LEFT JOIN installed_tracks i USING(track_key)
                 WHERE t.watch_id=?1 AND t.available=1 AND t.job=0"
            )?.query_map([watch], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<tokio_rusqlite::rusqlite::Result<_>>()?;
            let mut count = 0;
            {
                let mut queue = tx.prepare("UPDATE watch_tracks SET job=1, error=NULL WHERE id=?1")?;
                for (id, path) in tracks {
                    if !is_installed(path.as_deref().map(Path::new)) {
                        count += queue.execute([id])?;
                    }
                }
            }
            tx.commit()?;
            Ok::<_, tokio_rusqlite::rusqlite::Error>(count)
        }).await?)
    }

    pub async fn claim_track(&self) -> Result<Option<(i64, i64, String, String)>> {
        Ok(self
            .0
            .call(|db| {
                db.query_row(
                    "UPDATE watch_tracks SET job=2 WHERE id=(
                SELECT id FROM watch_tracks WHERE job=1 ORDER BY id LIMIT 1
            ) RETURNING id,watch_id,track_key,payload",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()
            })
            .await?)
    }

    pub async fn automatic_download_count(&self, watch: i64) -> Result<usize> {
        Ok(self
            .0
            .call(move |db| {
                db.query_row(
                    "SELECT count(*) FROM watch_tracks WHERE watch_id=? AND job=?",
                    params![watch, AUTOMATIC_QUEUED],
                    |row| row.get(0),
                )
            })
            .await?)
    }

    pub async fn claim_automatic_track(
        &self,
        watch: &Watch,
    ) -> Result<Option<(i64, String, String, String)>> {
        let (id, revision) = (watch.id, watch.revision);
        Ok(self
            .0
            .call(move |db| {
                db.query_row(
                    "UPDATE watch_tracks SET job=?3 WHERE id=(
                    SELECT id FROM watch_tracks WHERE watch_id=?1 AND job=3 ORDER BY id LIMIT 1
                ) AND EXISTS(SELECT 1 FROM watches WHERE id=?1 AND revision=?2 AND phase='running')
                RETURNING id,track_key,payload,title",
                    params![id, revision, AUTOMATIC_DOWNLOADING],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn automatic_download_reserves_the_track_and_recovers_on_restart() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path()).await?;
        store
            .save(
                None,
                "Album".into(),
                "https://music.youtube.com/playlist?list=OLAK5uy_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    .into(),
                true,
                false,
                None,
            )
            .await?;
        let watch = store.claim().await?.expect("watch ready to scan");
        let item = DownloadTrack {
            album: Album {
                release: Default::default(),
                title: "Album".into(),
                artists: vec![],
                tracks: vec![],
                cover: None,
                thumbnail: None,
            },
            track: Track {
                soundcloud: None,
                video: "fixture0001".into(),
                title: "Song".into(),
                artists: vec![],
                available: true,
                duration: None,
            },
            artists: vec![],
            number: 1,
            top_rank: None,
        };

        assert!(
            store
                .observe_track(&watch, "first".into(), &item, true)
                .await?
        );
        assert!(
            store
                .observe_track(&watch, "second".into(), &item, true)
                .await?
        );
        let queued = store.tracks(watch.id, false).await?;
        assert_eq!(
            queued.iter().map(|track| track.job).collect::<Vec<_>>(),
            [AUTOMATIC_QUEUED; 2]
        );
        assert!(store.queue_track(watch.id, queued[0].id).await?);
        assert_eq!(store.queue_watch_tracks(watch.id).await?, 0);
        assert!(store.claim_track().await?.is_none());

        let (first, _, _, _) = store
            .claim_automatic_track(&watch)
            .await?
            .expect("first download");
        assert_eq!(first, queued[0].id);
        let active = store.tracks(watch.id, false).await?;
        assert_eq!(
            active.iter().map(|track| track.job).collect::<Vec<_>>(),
            [AUTOMATIC_DOWNLOADING, AUTOMATIC_QUEUED]
        );

        store
            .finish_track(first, Some("Download failed".into()))
            .await?;
        let tracks = store.tracks(watch.id, false).await?;
        assert_eq!(tracks[0].job, 0);
        assert_eq!(tracks[0].error.as_deref(), Some("Download failed"));

        let installed = directory.path().join("Song.flac");
        std::fs::write(&installed, b"fixture")?;
        store.remember_install("first", Some(&installed)).await?;
        assert!(
            store
                .observe_track(&watch, "first".into(), &item, true)
                .await?
        );
        let (second, _, _, _) = store
            .claim_automatic_track(&watch)
            .await?
            .expect("second download");
        assert_eq!(second, queued[1].id);
        assert!(
            store
                .observe_track(&watch, "third".into(), &item, true)
                .await?
        );
        drop(store);

        let reopened = Store::open(directory.path()).await?;
        let recovered = reopened.tracks(watch.id, false).await?;
        assert!(recovered[0].installed());
        assert!(recovered.iter().all(|track| track.job == 0));
        assert!(reopened.claim_track().await?.is_none());
        Ok(())
    }
}
