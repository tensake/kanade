use anyhow::Result;
use tokio_rusqlite::rusqlite::{OptionalExtension, params};

use super::Store;

pub(crate) const SESSION_SECONDS: i64 = 30 * 24 * 60 * 60;

impl Store {
    pub async fn account(&self) -> Result<Option<(String, String)>> {
        Ok(self
            .0
            .call(|db| {
                db.query_row("SELECT username, password_hash FROM account", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()
            })
            .await?)
    }

    pub async fn session(&self, token: Vec<u8>) -> Result<Option<(String, bool)>> {
        Ok(self
            .0
            .call(move |db| {
                db.query_row(
                "SELECT CASE WHEN recovery THEN 'admin' ELSE (SELECT username FROM account) END,
                    recovery FROM account_sessions WHERE token=? AND expires_at>unixepoch()",
                [token],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()
            })
            .await?)
    }

    pub async fn open_session(
        &self,
        token: Vec<u8>,
        username: String,
        password_hash: Option<String>,
    ) -> Result<bool> {
        Ok(self.0.call(move |db| -> tokio_rusqlite::rusqlite::Result<bool> {
            let tx = db.transaction()?;
            tx.execute("DELETE FROM account_sessions WHERE expires_at<=unixepoch()", [])?;
            let created = tx.execute(
                "INSERT INTO account_sessions(token, expires_at, recovery)
                 SELECT ?1, unixepoch()+?2, ?3 IS NULL
                 WHERE ?3 IS NULL OR EXISTS(SELECT 1 FROM account WHERE password_hash=?3 AND username=?4)",
                params![token, SESSION_SECONDS, password_hash, username],
            )?;
            tx.commit()?;
            Ok(created != 0)
        }).await?)
    }

    pub async fn close_session(&self, token: Vec<u8>) -> Result<()> {
        self.0
            .call(move |db| db.execute("DELETE FROM account_sessions WHERE token=?", [token]))
            .await?;
        Ok(())
    }

    pub async fn update_account(
        &self,
        session: Vec<u8>,
        username: String,
        password_hash: Option<String>,
        replacement: Vec<u8>,
    ) -> Result<bool> {
        Ok(self.0.call(move |db| -> tokio_rusqlite::rusqlite::Result<bool> {
            let tx = db.transaction()?;
            let valid = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM account_sessions WHERE token=? AND expires_at>unixepoch())",
                [session], |row| row.get::<_, bool>(0),
            )?;
            if !valid {
                return Ok(false);
            }
            if let Some(password_hash) = password_hash {
                tx.execute(
                    "INSERT INTO account(id, username, password_hash) VALUES (1, ?, ?)
                     ON CONFLICT(id) DO UPDATE SET username=excluded.username, password_hash=excluded.password_hash",
                    params![username, password_hash],
                )?;
            } else {
                tx.execute("UPDATE account SET username=? WHERE id=1", [username])?;
            }
            tx.execute("DELETE FROM account_sessions", [])?;
            tx.execute(
                "INSERT INTO account_sessions VALUES (?, unixepoch()+?, 0)",
                params![replacement, SESSION_SECONDS],
            )?;
            tx.commit()?;
            Ok(true)
        }).await?)
    }
}
