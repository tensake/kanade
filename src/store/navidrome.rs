use anyhow::Result;
use tokio_rusqlite::rusqlite::{OptionalExtension, params};

use crate::navidrome::Settings;

use super::Store;

impl Store {
    pub async fn navidrome_settings(&self) -> Result<Option<Settings>> {
        Ok(self.0.call(|db| {
            db.query_row(
                "SELECT url, username, password, path_prefix, report_playback FROM navidrome_settings",
                [],
                |row| Ok(Settings {
                    url: row.get(0)?,
                    username: row.get(1)?,
                    password: row.get(2)?,
                    path_prefix: row.get(3)?,
                    report_playback: row.get(4)?,
                }),
            ).optional()
        }).await?)
    }

    pub async fn save_navidrome_settings(&self, settings: Option<Settings>) -> Result<()> {
        self.0
            .call(move |db| match settings {
                Some(settings) => db.execute(
                    "INSERT INTO navidrome_settings VALUES (1, ?, ?, ?, ?, ?)
                     ON CONFLICT(id) DO UPDATE SET url=excluded.url, username=excluded.username,
                         password=excluded.password, path_prefix=excluded.path_prefix,
                         report_playback=excluded.report_playback",
                    params![
                        settings.url,
                        settings.username,
                        settings.password,
                        settings.path_prefix,
                        settings.report_playback
                    ],
                ),
                None => db.execute("DELETE FROM navidrome_settings", []),
            })
            .await?;
        Ok(())
    }
}
