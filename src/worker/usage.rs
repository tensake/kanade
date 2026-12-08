mod search;

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::Serialize;
use tokio::{sync::Mutex, time::MissedTickBehavior};

use crate::store::{StorageTotals, Store};

use super::{
    library::{audio_path, library_entries},
    metadata::{Counts, Song, SongIdentity, Stamp},
};

const CACHE_AGE: Duration = Duration::from_secs(30);
pub const SECONDS_PER_DAY: i64 = 86_400;

#[derive(Clone)]
pub struct LibraryUsage {
    root: PathBuf,
    cache: Arc<Mutex<Cache>>,
}

#[derive(Default)]
struct Cache {
    snapshot: Option<(Instant, Arc<Inventory>)>,
    tags: HashMap<PathBuf, CachedTags>,
}

struct CachedTags {
    stamp: Stamp,
    identity: SongIdentity,
    song: Arc<LibrarySong>,
}

pub struct LibrarySong {
    pub duration: u64,
    pub recording_id: String,
    pub artist_id: String,
    pub isrc: String,
    pub genre: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub url: String,
    pub mime: &'static str,
    sort_title: String,
    search_credits: String,
}

impl LibrarySong {
    fn new(root: &Path, path: &Path, metadata: Option<&Song>) -> Option<Self> {
        let title = metadata.and_then(|song| song.title.clone()).or_else(|| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })?;
        let artist = metadata
            .map(|song| {
                if song.artists.is_empty() {
                    song.album_artist.clone().unwrap_or_default()
                } else {
                    song.artists.join(", ")
                }
            })
            .unwrap_or_default();
        let album = metadata
            .and_then(|song| song.album.clone())
            .unwrap_or_default();
        let search_credits = format!("{artist}\0{album}").to_lowercase();
        Some(Self {
            recording_id: metadata.map(|s| s.recording_id.clone()).unwrap_or_default(),
            artist_id: metadata.map(|s| s.artist_id.clone()).unwrap_or_default(),
            isrc: metadata.map(|s| s.isrc.clone()).unwrap_or_default(),
            genre: metadata.map(|s| s.genre.clone()).unwrap_or_default(),
            duration: metadata.and_then(|s| s.duration).unwrap_or_default(),
            sort_title: title.to_lowercase(),
            title,
            artist,
            album,
            url: super::playback::audio_url(root, path)?,
            mime: super::playback::mime(path)?,
            search_credits,
        })
    }

    fn match_rank(&self, query: &str) -> Option<u8> {
        if self.sort_title == query {
            Some(0)
        } else if self.sort_title.starts_with(query) {
            Some(1)
        } else if self.sort_title.contains(query) {
            Some(2)
        } else if self.search_credits.contains(query) {
            Some(3)
        } else {
            None
        }
    }
}

#[derive(Default, Serialize)]
pub struct Overview {
    pub songs: u64,
    pub albums: usize,
    pub artists: usize,
    pub unreadable: usize,
}

#[derive(Default)]
pub struct Inventory {
    pub overview: Overview,
    pub totals: StorageTotals,
    pub disk: Option<DiskSpace>,
    pub songs: Vec<Arc<LibrarySong>>,
    day: i64,
    incomplete: bool,
    by_file_day: BTreeMap<i64, StorageTotals>,
}

pub struct DiskSpace {
    pub available: u64,
    pub capacity: u64,
}

pub enum Reading {
    Estimated,
    Measured,
    Partial,
}

pub struct HistoryPoint {
    pub day: i64,
    pub reading: Option<(StorageTotals, Reading)>,
}

fn day(time: SystemTime) -> i64 {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i128::from(duration.as_secs()),
        Err(error) => {
            let duration = error.duration();
            -i128::from(duration.as_secs()) - i128::from(duration.subsec_nanos() > 0)
        }
    };
    seconds.div_euclid(i128::from(SECONDS_PER_DAY)) as i64
}

fn file_day(metadata: &fs::Metadata, today: i64) -> i64 {
    [metadata.created(), metadata.modified()]
        .into_iter()
        .filter_map(Result::ok)
        .map(day)
        .min()
        .unwrap_or(today)
        .min(today)
}

impl LibraryUsage {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            cache: Default::default(),
        }
    }

    pub async fn snapshot(&self) -> Result<Arc<Inventory>> {
        let mut cache = self.cache.clone().lock_owned().await;
        if let Some((scanned_at, inventory)) = &cache.snapshot
            && scanned_at.elapsed() < CACHE_AGE
            && inventory.day == day(SystemTime::now())
        {
            return Ok(inventory.clone());
        }
        let root = self.root.clone();
        // Keep a single refresh in flight even if the request that started it disconnects.
        tokio::spawn(async move {
            let previous = std::mem::take(&mut cache.tags);
            let (inventory, tags) =
                tokio::task::spawn_blocking(move || scan(&root, previous)).await??;
            let inventory = Arc::new(inventory);
            cache.snapshot = Some((Instant::now(), inventory.clone()));
            cache.tags = tags;
            Ok(inventory)
        })
        .await?
    }

    pub async fn record_history(self, store: Store) {
        let mut polling = tokio::time::interval(Duration::from_secs(60 * 60));
        polling.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            polling.tick().await;
            match self.snapshot().await {
                Ok(inventory) if !inventory.incomplete => {
                    if let Err(error) = store
                        .record_library_storage(inventory.day, inventory.totals)
                        .await
                    {
                        eprintln!("Record library storage: {error:#}");
                    }
                }
                Ok(_) => eprintln!("Skipped recording storage after an incomplete library scan"),
                Err(error) => eprintln!("Scan library storage: {error:#}"),
            }
        }
    }
}

impl Inventory {
    pub async fn history(&self, store: &Store, days: u16) -> Result<Vec<HistoryPoint>> {
        let measured = store.library_storage_history(self.day).await?;
        Ok(self.history_points(&measured, days))
    }

    fn history_points(
        &self,
        measured: &BTreeMap<i64, StorageTotals>,
        days: u16,
    ) -> Vec<HistoryPoint> {
        let first = measured.first_key_value().map_or(self.day, |(&day, _)| day);
        let from = self.day - i64::from(days.saturating_sub(1));
        let mut file_days = self.by_file_day.iter().peekable();
        let mut estimate = StorageTotals::default();
        (from..=self.day)
            .map(|day| {
                while file_days.peek().is_some_and(|&(&date, _)| date <= day) {
                    if let Some((_, &totals)) = file_days.next() {
                        estimate.add(totals);
                    }
                }
                let reading = if day == self.day && !self.incomplete {
                    Some((self.totals, Reading::Measured))
                } else if let Some(&sample) = measured.get(&day) {
                    Some((sample, Reading::Measured))
                } else if day == self.day {
                    Some((self.totals, Reading::Partial))
                } else if day < first {
                    Some((estimate, Reading::Estimated))
                } else {
                    None
                };
                HistoryPoint { day, reading }
            })
            .collect()
    }
}

fn scan(
    root: &Path,
    mut previous: HashMap<PathBuf, CachedTags>,
) -> Result<(Inventory, HashMap<PathBuf, CachedTags>)> {
    let today = day(SystemTime::now());
    let mut inventory = Inventory {
        day: today,
        disk: fs2::statvfs(root).ok().map(|disk| DiskSpace {
            available: disk.available_space(),
            capacity: disk.total_space(),
        }),
        ..Default::default()
    };
    let mut counts = Counts::default();
    let mut tags = HashMap::new();
    for entry in library_entries(root) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.depth() == 0 => return Err(error).context("Open music directory"),
            Err(_) => {
                inventory.incomplete = true;
                inventory.overview.unreadable += 1;
                continue;
            }
        };
        if !entry.file_type().is_file()
            || entry
                .file_name()
                .to_string_lossy()
                .starts_with(".audio-audit-")
        {
            continue;
        }
        let path = entry.path();
        let audio = audio_path(path);
        let metadata = match entry.metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => {
                inventory.incomplete = true;
                inventory.overview.unreadable += 1;
                continue;
            }
        };
        let totals = StorageTotals {
            bytes: metadata.len(),
            songs: u64::from(audio),
        };
        inventory.totals.add(totals);
        // Keep one baseline bucket so even very old files use constant history memory.
        let date = file_day(&metadata, today).max(today - 365);
        inventory.by_file_day.entry(date).or_default().add(totals);
        if !audio {
            continue;
        }
        let cached = Stamp::from_metadata(&metadata).and_then(|stamp| {
            if let Some(cached) = previous.remove(path)
                && cached.stamp == stamp
            {
                return Ok(cached);
            }
            let song = Song::read_with_stamp(path.to_owned(), stamp, false, true)?;
            let display =
                LibrarySong::new(root, path, Some(&song)).context("Build library song")?;
            Ok(CachedTags {
                identity: SongIdentity::from_song(&song),
                stamp: song.stamp,
                song: Arc::new(display),
            })
        });
        match cached {
            Ok(cached) => {
                counts.add(&cached.identity);
                inventory.songs.push(cached.song.clone());
                tags.insert(entry.into_path(), cached);
            }
            Err(_) => {
                inventory.overview.unreadable += 1;
                if let Some(song) = LibrarySong::new(root, path, None) {
                    inventory.songs.push(Arc::new(song));
                }
            }
        }
    }
    inventory.overview.songs = inventory.totals.songs;
    inventory.overview.albums = counts.albums.len();
    inventory.overview.artists = counts.artists.len();
    inventory
        .songs
        .sort_unstable_by(|a, b| (&a.sort_title, &a.url).cmp(&(&b.sort_title, &b.url)));
    Ok((inventory, tags))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tracks_file_dates_and_persists_measurements_separately() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("music");
        fs::create_dir(&root)?;
        let old = root.join("song.FLAC");
        fs::write(&old, b"old")?;
        let old_time = SystemTime::now() - Duration::from_secs(4 * SECONDS_PER_DAY as u64);
        fs::File::open(&old)?.set_times(fs::FileTimes::new().set_modified(old_time))?;
        fs::write(root.join("song.lrc"), b"lyrics")?;
        let quarantine = root.join(".audio-audit-doctor-duplicates");
        fs::create_dir(&quarantine)?;
        fs::write(quarantine.join("copy.opus"), b"ignored")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&old, root.join("link.mp3"))?;

        let usage = LibraryUsage::new(root);
        let (first, second) = tokio::try_join!(usage.snapshot(), usage.snapshot())?;
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!((first.totals.bytes, first.overview.songs), (9, 1));
        assert_eq!(first.by_file_day[&day(old_time)].bytes, 3);
        assert!(
            first
                .disk
                .as_ref()
                .is_some_and(|d| d.capacity >= d.available)
        );

        let today = first.day;
        let store = Store::open(temp.path()).await?;
        for bytes in [12, 15] {
            store
                .record_library_storage(today - 2, StorageTotals { bytes, songs: 2 })
                .await?;
        }
        drop(store);
        let store = Store::open(temp.path()).await?;
        let points = first.history(&store, 7).await?;
        assert_eq!(points.len(), 7);
        assert_eq!(points[0].day, today - 6);
        assert!(matches!(
            points[2].reading,
            Some((StorageTotals { bytes: 3, songs: 1 }, Reading::Estimated))
        ));
        assert!(matches!(
            points[4].reading,
            Some((
                StorageTotals {
                    bytes: 15,
                    songs: 2
                },
                Reading::Measured
            ))
        ));
        assert!(points[5].reading.is_none());
        assert!(matches!(
            points[6].reading,
            Some((StorageTotals { bytes: 9, songs: 1 }, Reading::Measured))
        ));
        Ok(())
    }
}
