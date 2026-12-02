use std::collections::BTreeMap;

use anyhow::Result;

use super::{Store, params};

#[derive(Clone, Copy, Default)]
pub(crate) struct StorageTotals {
    pub bytes: u64,
    pub songs: u64,
}

impl StorageTotals {
    pub fn add(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.songs = self.songs.saturating_add(other.songs);
    }
}

impl Store {
    pub async fn record_library_storage(&self, day: i64, totals: StorageTotals) -> Result<()> {
        self.0
            .call(move |db| {
                let tx = db.transaction()?;
                tx.execute(
                    "INSERT INTO library_storage_history(day,bytes,songs) VALUES (?1,?2,?3)
                     ON CONFLICT(day) DO UPDATE SET bytes=excluded.bytes,songs=excluded.songs",
                    params![day, totals.bytes, totals.songs],
                )?;
                tx.execute(
                    "DELETE FROM library_storage_history WHERE day < ?",
                    [day - 399],
                )?;
                tx.commit()
            })
            .await?;
        Ok(())
    }

    pub async fn library_storage_history(
        &self,
        today: i64,
    ) -> Result<BTreeMap<i64, StorageTotals>> {
        Ok(self
            .0
            .call(move |db| {
                let mut query = db.prepare(
                    "SELECT day,bytes,songs FROM library_storage_history WHERE day BETWEEN ? AND ?",
                )?;
                query
                    .query_map([today - 399, today], |row| {
                        Ok((
                            row.get(0)?,
                            StorageTotals {
                                bytes: row.get(1)?,
                                songs: row.get(2)?,
                            },
                        ))
                    })?
                    .collect()
            })
            .await?)
    }
}
