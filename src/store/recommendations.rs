use super::{Store, now};
use crate::recommendations::model::*;
use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use tokio_rusqlite::rusqlite::{OptionalExtension, Transaction, params};

pub fn migrate(tx: &Transaction<'_>) -> tokio_rusqlite::rusqlite::Result<()> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS rec_settings(owner TEXT PRIMARY KEY, config TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS rec_jobs(owner TEXT, kind TEXT, due INTEGER DEFAULT 0, requested INTEGER DEFAULT 0, status TEXT DEFAULT '', generation INTEGER, playlist_id TEXT, synced INTEGER DEFAULT 0, PRIMARY KEY(owner,kind));
 CREATE TABLE IF NOT EXISTS rec_generations(id INTEGER PRIMARY KEY, owner TEXT, kind TEXT, created INTEGER, data TEXT);
 CREATE INDEX IF NOT EXISTS rec_history ON rec_generations(owner,created);
 CREATE TABLE IF NOT EXISTS rec_feedback(owner TEXT,generation INTEGER,position INTEGER,action TEXT,PRIMARY KEY(owner,generation,position,action));
 CREATE TABLE IF NOT EXISTS rec_listens(owner TEXT,source TEXT,at INTEGER,identity TEXT,data TEXT,PRIMARY KEY(owner,source,at,identity));
 CREATE TABLE IF NOT EXISTS rec_track_keys(owner TEXT,key TEXT,generation INTEGER,position INTEGER, PRIMARY KEY(owner,key,generation,position));
 CREATE TABLE IF NOT EXISTS rec_requests(owner TEXT,generation INTEGER,position INTEGER, PRIMARY KEY(owner,generation,position));
 CREATE TABLE IF NOT EXISTS rec_cache(key TEXT PRIMARY KEY,stamp INTEGER,data TEXT);")
}
pub fn migrate_trials(tx: &Transaction<'_>) -> tokio_rusqlite::rusqlite::Result<()> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS rec_trials(owner TEXT NOT NULL,kind TEXT NOT NULL,path TEXT NOT NULL,destination TEXT NOT NULL,PRIMARY KEY(owner,path));
        CREATE TABLE IF NOT EXISTS rec_ratings(owner TEXT NOT NULL,remote TEXT NOT NULL,action TEXT NOT NULL,data TEXT NOT NULL,PRIMARY KEY(owner,remote));")
}
#[derive(Default)]
pub struct Job {
    pub due: i64,
    pub status: String,
    pub generation: i64,
    pub updated: i64,
    pub remote: Option<String>,
    pub synced: bool,
    pub playlist: Playlist,
}
impl Store {
    pub async fn rec_trial(
        &self,
        owner: String,
        kind: Kind,
        path: String,
        destination: String,
    ) -> Result<()> {
        self.0
            .call(move |db| {
                db.execute(
                    "INSERT OR IGNORE INTO rec_trials VALUES(?,?,?,?)",
                    params![owner, kind.key(), path, destination],
                )
            })
            .await?;
        Ok(())
    }

    pub async fn rec_trials(&self, owner: String, kind: Kind) -> Result<Vec<(String, String)>> {
        Ok(self
            .0
            .call(move |db| {
                let mut stmt =
                    db.prepare("SELECT path,destination FROM rec_trials WHERE owner=? AND kind=?")?;
                stmt.query_map(params![owner, kind.key()], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect()
            })
            .await?)
    }

    pub async fn rec_finish_trial(&self, owner: String, path: String) -> Result<()> {
        self.0
            .call(move |db| {
                db.execute(
                    "DELETE FROM rec_trials WHERE owner=? AND path=?",
                    params![owner, path],
                )
            })
            .await?;
        Ok(())
    }

    pub async fn rec_ratings(
        &self,
        owner: String,
        ratings: Vec<(Song, &'static str)>,
    ) -> Result<()> {
        self.0
            .call_raw(move |db| -> Result<()> {
                let tx = db.transaction()?;
                for (song, action) in ratings {
                    if action.is_empty() {
                        tx.execute(
                            "DELETE FROM rec_ratings WHERE owner=? AND remote=?",
                            params![owner, song.remote],
                        )?;
                    } else {
                        tx.execute(
                            "INSERT OR REPLACE INTO rec_ratings VALUES(?,?,?,?)",
                            params![owner, song.remote, action, serde_json::to_string(&song)?],
                        )?;
                    }
                }
                Ok(tx.commit()?)
            })
            .await?
    }
    pub async fn rec_activity(&self, owner: String) -> Result<Vec<(Kind, &'static str)>> {
        Ok(self.0.call(move |db| {
            let mut query = db.prepare("SELECT kind,status FROM rec_jobs WHERE owner=? AND status IN ('Generating','Queued','Preparing downloads') ORDER BY status,kind")?;
            let rows = query.query_map([owner], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
            let mut tasks = Vec::new();
            for row in rows {
                let (kind, status) = row?;
                if let Some(kind) = Kind::parse(&kind) {
                    let status = match status.as_str() {
                        "Generating" => "Generating",
                        "Preparing downloads" => "Preparing downloads",
                        _ => "Queued",
                    };
                    tasks.push((kind, status));
                }
            }
            Ok::<_, tokio_rusqlite::rusqlite::Error>(tasks)
        }).await?)
    }
    pub async fn rec_download_preparation(
        &self,
        owner: String,
        kind: Kind,
        preparing: bool,
    ) -> Result<()> {
        let (before, after) = if preparing {
            ("", "Preparing downloads")
        } else {
            ("Preparing downloads", "")
        };
        self.0
            .call(move |db| {
                db.execute(
                    "UPDATE rec_jobs SET status=? WHERE owner=? AND kind=? AND status=?",
                    params![after, owner, kind.key(), before],
                )
            })
            .await?;
        Ok(())
    }
    pub async fn rec_config(&self, owner: String) -> Result<Config> {
        self.0
            .call_raw(move |db| -> Result<_> {
                let row: Option<String> = db
                    .query_row(
                        "SELECT config FROM rec_settings WHERE owner=?",
                        [owner],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(row
                    .map(|r| serde_json::from_str(&r))
                    .transpose()?
                    .unwrap_or_default())
            })
            .await?
    }
    pub async fn rec_settings(&self, owner: String, c: Config, next: i64) -> Result<()> {
        let data = serde_json::to_string(&c)?;
        self.0
            .call(move |db| {
                let tx = db.transaction()?;
                tx.execute(
                    "INSERT OR REPLACE INTO rec_settings VALUES(?,?)",
                    params![owner, data],
                )?;
                tx.execute(
                    "UPDATE rec_jobs SET due=? WHERE owner=? AND generation IS NOT NULL",
                    params![next, owner],
                )?;
                tx.commit()
            })
            .await?;
        Ok(())
    }
    pub async fn rec_job(&self, owner: String, k: Kind) -> Result<Job> {
        self.0.call_raw(move |db| -> Result<Job> {
            let row = db.query_row(
                "SELECT due,status,ifnull(generation,0),ifnull(created,0),playlist_id,synced,data
                 FROM rec_jobs j LEFT JOIN rec_generations g ON g.id=j.generation
                 WHERE j.owner=? AND j.kind=?",
                params![owner,k.key()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get::<_,Option<String>>(6)?)))
                .optional()?;
            let Some((due,status,generation,updated,remote,synced,data))=row else{return Ok(Job::default())};
            let mut playlist:Playlist=data.map(|r|serde_json::from_str(&r)).transpose()?.unwrap_or_default();
            let mut requests=db.prepare("SELECT position FROM rec_requests WHERE owner=? AND generation=?")?;
            for pos in requests.query_map(params![owner,generation],|r|r.get::<_,usize>(0))? {
                if let Some(s)=playlist.tracks.get_mut(pos?) && !s.owned() && s.job.is_none()
                    && !matches!(s.acquisition.as_str(), crate::recommendations::SCAN_REQUESTED | crate::recommendations::AWAITING_SCAN) {
                    s.acquisition="Requested".into();
                }
            }
            Ok(Job{due,status,generation,updated,remote,synced,playlist})
        }).await?
    }
    pub async fn rec_request(&self, owner: String, k: Kind) -> Result<()> {
        self.0.call(move|db|db.execute("INSERT INTO rec_jobs(owner,kind,requested,status) VALUES(?,?,1,'Queued') ON CONFLICT(owner,kind) DO UPDATE SET requested=1,status='Queued' WHERE status<>'Generating'",params![owner,k.key()])).await?;
        Ok(())
    }
    pub async fn rec_claim(&self, owner: String, k: Kind, enabled: bool) -> Result<bool> {
        Ok(self.0.call(move|db|{db.execute("INSERT OR IGNORE INTO rec_jobs(owner,kind) VALUES(?,?)",params![owner,k.key()])?;db.execute("UPDATE rec_jobs SET status='Generating',requested=0 WHERE owner=? AND kind=? AND (requested=1 OR (? AND due<=?)) AND status<>'Generating'",params![owner,k.key(),enabled,now()])}).await?>0)
    }
    pub async fn rec_recover(&self) -> Result<()> {
        self.0
            .call(|db| {
                db.execute(
                    "UPDATE rec_jobs SET status='Queued',requested=1 WHERE status='Generating'",
                    [],
                )?;
                db.execute(
                    "UPDATE rec_jobs SET status='' WHERE status='Preparing downloads'",
                    [],
                )
            })
            .await?;
        Ok(())
    }
    pub async fn rec_failed(&self, owner: String, k: Kind, status: &'static str) -> Result<()> {
        self.0
            .call(move |db| {
                db.execute(
                    "UPDATE rec_jobs SET status=?,due=? WHERE owner=? AND kind=?",
                    params![status, now() + 900, owner, k.key()],
                )
            })
            .await?;
        Ok(())
    }
    pub async fn rec_publish(&self, owner: String, k: Kind, p: &Playlist, due: i64) -> Result<()> {
        let data = serde_json::to_string(p)?;
        let aliases: Vec<_> = p.tracks.iter().map(Song::aliases).collect();
        self.0.call(move |db| {
            let tx=db.transaction()?;
            tx.execute("INSERT INTO rec_generations(owner,kind,created,data) VALUES(?,?,?,?)",params![owner,k.key(),now(),data])?;
            let id=tx.last_insert_rowid();
            tx.execute("UPDATE rec_jobs SET generation=?,status='',due=?,synced=0 WHERE owner=? AND kind=?",params![id,due,owner,k.key()])?;
            for (position,keys) in aliases.into_iter().enumerate(){
                for key in keys {tx.execute("INSERT OR IGNORE INTO rec_track_keys VALUES(?,?,?,?)",params![owner,key,id,position])?;}
            }
            tx.commit()
        }).await?;
        Ok(())
    }
    pub async fn rec_update(&self, owner: String, k: Kind, j: Job) -> Result<()> {
        let data = serde_json::to_string(&j.playlist)?;
        self.0.call(move |db| {
            let tx=db.transaction()?;
            tx.execute("UPDATE rec_jobs SET playlist_id=?,synced=? WHERE owner=? AND kind=? AND generation=?",params![j.remote,j.synced,owner,k.key(),j.generation])?;
            tx.execute("UPDATE rec_generations SET data=? WHERE owner=? AND id=?",params![data,owner,j.generation])?;
            for (pos,s) in j.playlist.tracks.iter().enumerate(){
                if s.job.is_some() || s.owned() || crate::recommendations::terminal_match_status(&s.acquisition) || s.acquisition=="Artist blocked"
                    || matches!(s.acquisition.as_str(), crate::recommendations::SHARED_LIBRARY_REQUIRED
                        | crate::recommendations::SCAN_REQUESTED | crate::recommendations::AWAITING_SCAN) {
                    tx.execute("DELETE FROM rec_requests WHERE owner=? AND generation=? AND position=?",params![owner,j.generation,pos])?;
                }
            }
            tx.commit()
        }).await?;
        Ok(())
    }
    pub async fn rec_acquire(&self, owner: String, id: i64, pos: usize) -> Result<()> {
        self.0.call(move |db| db.execute(
            "INSERT OR IGNORE INTO rec_requests SELECT owner,id,? FROM rec_generations
             WHERE owner=? AND id=? AND kind IN ('weekly','gems') AND id IN (SELECT generation FROM rec_jobs)
             AND json_array_length(data,'$.tracks')>?",
            params![pos,owner,id,pos])).await?;
        Ok(())
    }
    pub async fn rec_feedback(
        &self,
        owner: String,
        id: i64,
        pos: usize,
        action: String,
    ) -> Result<bool> {
        self.0
            .call_raw(move |db| -> Result<bool> {
                let Some(data) = db
                    .query_row(
                        "SELECT data FROM rec_generations WHERE id=? AND owner=?",
                        params![id, owner],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                else {
                    return Ok(false);
                };
                let p: Playlist = serde_json::from_str(&data)?;
                if pos >= p.tracks.len() {
                    return Ok(false);
                }
                db.execute(
                    "INSERT OR IGNORE INTO rec_feedback VALUES(?,?,?,?)",
                    params![owner, id, pos, action],
                )?;
                Ok(true)
            })
            .await?
    }
    pub async fn rec_history(&self, owner: String, k: Kind, cooldown: i64) -> Result<History> {
        self.0
            .call_raw(move |db| -> Result<History> {
                let mut h = History::default();
                let mut stmt = db.prepare(
                    "SELECT kind,created,data FROM rec_generations WHERE owner=? AND created>=?",
                )?;
                let mut rows = stmt.query(params![owner, now() - DAY * cooldown.max(7)])?;
                while let Some(r) = rows.next()? {
                    let other: String = r.get(0)?;
                    let age = now() - r.get::<_, i64>(1)?;
                    if (k.external()
                        && Kind::parse(&other).is_some_and(Kind::external)
                        && age < cooldown * DAY)
                        || (k.key() != other && age < 7 * DAY)
                    {
                        for s in serde_json::from_str::<Playlist>(&r.get::<_, String>(2)?)?.tracks {
                            h.recent.insert(s);
                        }
                    }
                }
                let mut stmt = db.prepare(
                    "SELECT action,json_extract(data,'$.tracks['||position||']')
                FROM rec_feedback f JOIN rec_generations g ON f.generation=g.id WHERE f.owner=?",
                )?;
                let mut rows = stmt.query([&owner])?;
                while let Some(r) = rows.next()? {
                    let s: Song = serde_json::from_str(&r.get::<_, String>(1)?)?;
                    let action: String = r.get(0)?;
                    if matches!(action.as_str(), "listen" | "favourite" | "more") {
                        h.liked_artists.insert(norm(&s.artist));
                        for p in &s.sources {
                            *h.provider_engagement.entry(p.clone()).or_default() += 1;
                        }
                    } else if action == "song" {
                        h.blocked.insert(s);
                    } else if action == "artist" {
                        h.blocked_artists.insert(norm(&s.artist));
                    }
                }
                let mut stmt = db.prepare("SELECT action,data FROM rec_ratings WHERE owner=?")?;
                let mut rows = stmt.query([&owner])?;
                let mut artist_votes = std::collections::HashMap::<String, (usize, usize)>::new();
                while let Some(row) = rows.next()? {
                    let action: String = row.get(0)?;
                    let song: Song = serde_json::from_str(&row.get::<_, String>(1)?)?;
                    let artist = norm(&song.artist);
                    let votes = artist_votes.entry(artist.clone()).or_default();
                    if action == "song" {
                        votes.0 += 1;
                        h.blocked.insert(song);
                    } else {
                        votes.1 += 1;
                        h.liked_artists.insert(artist);
                    }
                }
                h.blocked_artists
                    .extend(
                        artist_votes
                            .into_iter()
                            .filter_map(|(artist, (bad, good))| {
                                (!artist.is_empty() && bad >= 3 && bad > good).then_some(artist)
                            }),
                    );
                Ok(h)
            })
            .await?
    }
    pub async fn recommendation_profile(
        &self,
        owner: String,
        source: String,
        mut pool: Pool,
        at: i64,
    ) -> Result<Pool> {
        self.0.call_raw(move |db| -> Result<Pool>{
            let mut stmt=db.prepare("SELECT at,data FROM rec_listens WHERE owner=? AND source IN ('navidrome',?) ORDER BY at")?;
            let events=stmt.query_map(params![owner,source],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?;
            crate::recommendations::apply_events(&mut pool,events.map(|row| {
                let (ts,data)=row?;Ok((ts,serde_json::from_str(&data)?))
            }),at)?;
            Ok(pool)
        }).await?
    }

    #[cfg(test)]
    pub async fn rec_listens(&self, owner: String, source: String) -> Result<Vec<(i64, Song)>> {
        self.0.call_raw(move|db|->Result<_>{let mut stmt=db.prepare("SELECT at,data FROM rec_listens WHERE owner=? AND source IN ('player','navidrome',?) ORDER BY at")?;let mut rows=stmt.query(params![owner,source])?;let mut events=vec![];while let Some(r)=rows.next()?{events.push((r.get(0)?,serde_json::from_str(&r.get::<_,String>(1)?)?))}Ok(events)}).await?
    }
    pub async fn rec_append(
        &self,
        owner: String,
        source: String,
        events: Vec<(i64, Song)>,
    ) -> Result<()> {
        self.0
            .call_raw(move |db| -> Result<()> {
                let tx = db.transaction()?;
                for (at, s) in events {
                    let inserted=tx.execute(
                        "INSERT OR IGNORE INTO rec_listens VALUES(?,?,?,?,?)",
                        params![
                            owner,
                            source,
                            at,
                            s.aliases()[0],
                            serde_json::to_string(&s)?
                        ],
                    )?;
                    if inserted>0 {
                        for key in s.aliases() {
                            let mut stmt=tx.prepare("SELECT g.id,position,json_extract(data,'$.tracks['||position||']') FROM rec_track_keys t JOIN rec_generations g ON g.id=t.generation WHERE t.owner=? AND t.key=? AND g.created<=?")?;
                            let mut rows=stmt.query(params![owner,key,at])?;
                            while let Some(r)=rows.next()?{
                                if serde_json::from_str::<Song>(&r.get::<_,String>(2)?)?.matches(&s){
                                    tx.execute("INSERT OR IGNORE INTO rec_feedback VALUES(?,?,?,'listen')",params![owner,r.get::<_,i64>(0)?,r.get::<_,usize>(1)?])?;
                                }
                            }
                        }
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?
    }
    pub async fn popularity_cache(
        &self,
        prefix: &'static str,
    ) -> Result<std::collections::HashMap<String, (i64, Option<u64>)>> {
        Ok(self
            .0
            .call(move |db| {
                let mut stmt = db.prepare(
                    "SELECT key,stamp,json_extract(data,'$') FROM rec_cache WHERE key GLOB ?",
                )?;
                stmt.query_map([format!("{prefix}*")], |r| {
                    Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))
                })?
                .collect()
            })
            .await?)
    }
    pub async fn rec_cached<T: DeserializeOwned>(&self, key: String) -> Result<Option<(i64, T)>> {
        let row = self
            .0
            .call(move |db| {
                db.query_row("SELECT stamp,data FROM rec_cache WHERE key=?", [key], |r| {
                    Ok((r.get(0)?, r.get::<_, String>(1)?))
                })
                .optional()
            })
            .await?;
        row.map(|(t, s)| Ok((t, serde_json::from_str(&s)?)))
            .transpose()
    }
    pub async fn rec_cache<T: Serialize>(&self, key: String, value: &T) -> Result<()> {
        let data = serde_json::to_string(value)?;
        self.0
            .call(move |db| {
                db.execute(
                    "INSERT OR REPLACE INTO rec_cache VALUES(?,?,?)",
                    params![key, now(), data],
                )
            })
            .await?;
        Ok(())
    }
}
