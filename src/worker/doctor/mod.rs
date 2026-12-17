mod files;
mod plan;
mod refine;

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde::{Serialize, Serializer};
use tokio_util::sync::CancellationToken;

use super::Library;
use crate::{
    catalog::Catalog,
    settings::{AudioFormat, DownloadSettings},
    store::Store,
};

#[derive(Clone, Default)]
pub struct Doctor(Arc<Mutex<Jobs>>);

#[derive(Default)]
struct Jobs {
    by_scope: HashMap<Option<i64>, Job>,
    open: BTreeMap<u64, Option<i64>>,
    queue: VecDeque<Option<i64>>,
    latest: Option<i64>,
    sequence: u64,
}

struct Job {
    run: Run,
    name: String,
    pending: Option<Work>,
    plan: Option<Arc<plan::Plan>>,
}

#[derive(Clone, Default)]
pub(super) struct Run {
    status: Arc<Mutex<Status>>,
    cancel: CancellationToken,
    quarantine: Arc<Mutex<Vec<files::QuarantinedSong>>>,
}

enum Work {
    Analyze(Options),
    Optimize(Arc<plan::Plan>),
}

#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Doctor run was stopped")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Clone, Serialize)]
pub struct Options {
    #[serde(serialize_with = "serialize_output_format")]
    format: Option<AudioFormat>,
    bitrate: Option<u16>,
    layout: Option<String>,
    cover: bool,
    lyrics: bool,
    deduplicate: bool,
}

fn serialize_output_format<S: Serializer>(
    format: &Option<AudioFormat>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(format.map_or("keep", AudioFormat::extension))
}

// Record the requested bitrate so a variable-rate encoder is not applied repeatedly.
fn bitrate_encoder(rate: u16) -> String {
    format!("kanade ({rate} kbps)")
}

impl Options {
    pub const BITRATES: [u16; 8] = [64, 96, 128, 160, 192, 224, 256, 320];

    pub fn new(
        format: &str,
        bitrate: &str,
        layout: String,
        sort: bool,
        cover: bool,
        lyrics: bool,
        deduplicate: bool,
    ) -> Result<Self> {
        let keep = matches!(format, "keep" | "original");
        let settings = DownloadSettings::new(
            if keep { "mp3" } else { format },
            if sort {
                layout
            } else {
                crate::settings::DEFAULT_LAYOUT.into()
            },
        )?;
        let bitrate = if bitrate.is_empty() {
            None
        } else {
            if keep || settings.format == AudioFormat::Flac {
                bail!("Choose MP3, M4A, or Opus to set a bitrate");
            }
            let rate: u16 = bitrate.parse().context("Choose a supported bitrate")?;
            if !Self::BITRATES.contains(&rate) {
                bail!("Choose a supported bitrate");
            }
            Some(rate)
        };
        Ok(Self {
            format: (!keep).then_some(settings.format),
            bitrate,
            layout: sort.then_some(settings.layout),
            cover,
            lyrics,
            deduplicate,
        })
    }
}

#[derive(Clone, Default, Serialize)]
pub struct Status {
    pub id: u64,
    #[serde(skip)]
    pub watch: Option<i64>,
    options: Option<Options>,
    pub phase: Phase,
    pub stopping: bool,
    pub analyzed: usize,
    pub duplicate_candidates: usize,
    pub fingerprinted: usize,
    pub songs: usize,
    pub albums: usize,
    pub artists: usize,
    pub planned: usize,
    pub planned_albums: usize,
    pub optimized: usize,
    pub missing_tags: usize,
    pub deferred_sidecars: usize,
    pub duplicates: usize,
    pub quarantined: usize,
    pub deleted: usize,
    pub moves: usize,
    pub conversions: usize,
    pub covers: usize,
    pub lyrics: usize,
    pub processed: usize,
    pub changed: usize,
    pub unresolved: usize,
    pub errors: usize,
    pub messages: Vec<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    QueuedAnalysis,
    Analyzing,
    Review,
    QueuedOptimization,
    Optimizing,
    Complete,
    Failed,
    Cancelled,
}

impl Phase {
    fn is_active(self) -> bool {
        matches!(
            self,
            Self::QueuedAnalysis | Self::Analyzing | Self::QueuedOptimization | Self::Optimizing
        )
    }

    pub fn is_open(self) -> bool {
        self.is_active() || self == Self::Review
    }
}

#[derive(Serialize)]
pub struct RunSummary {
    id: u64,
    watch: Option<i64>,
    latest: bool,
    name: String,
    phase: Phase,
    stopping: bool,
    count: usize,
    total: usize,
}

impl Run {
    fn snapshot(&self) -> Status {
        self.status.lock().expect("Doctor run status").clone()
    }

    fn update(&self, update: impl FnOnce(&mut Status)) {
        update(&mut self.status.lock().expect("Doctor run status"));
    }

    fn check_cancelled(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err(Cancelled.into());
        }
        Ok(())
    }

    fn error(&self, path: Option<&Path>, error: anyhow::Error) {
        eprintln!(
            "Library Doctor {}: {error:#}",
            path.map_or_else(String::new, |p| p.display().to_string())
        );
        self.update(|status| {
            status.errors += 1;
            if status.messages.len() < 12 {
                let file = path.map_or_else(String::new, |path| format!("{} — ", path.display()));
                status
                    .messages
                    .push(format!("{file}{error:#}").chars().take(500).collect());
            }
        });
    }
}

impl Doctor {
    pub fn status(&self) -> Status {
        let jobs = self.0.lock().expect("Doctor jobs");
        jobs.by_scope
            .get(&jobs.latest)
            .map_or_else(Status::default, |job| job.run.snapshot())
    }

    pub fn scoped_status(&self, watch: Option<i64>) -> Status {
        self.0
            .lock()
            .expect("Doctor jobs")
            .by_scope
            .get(&watch)
            .map_or_else(Status::default, |job| job.run.snapshot())
    }

    pub fn open_runs(&self) -> Vec<RunSummary> {
        let jobs = self.0.lock().expect("Doctor jobs");
        jobs.open
            .values()
            .map(|watch| {
                let job = &jobs.by_scope[watch];
                let status = job.run.status.lock().expect("Doctor run status");
                let (count, total) = match status.phase {
                    Phase::Analyzing if status.duplicate_candidates > 0 => {
                        (status.fingerprinted, status.duplicate_candidates)
                    }
                    Phase::QueuedAnalysis | Phase::Analyzing => (status.analyzed, status.songs),
                    _ => (status.processed, status.planned),
                };
                RunSummary {
                    id: status.id,
                    watch: status.watch,
                    latest: status.watch == jobs.latest,
                    name: job.name.clone(),
                    phase: status.phase,
                    stopping: status.stopping,
                    count,
                    total,
                }
            })
            .collect()
    }

    pub fn duplicate_paths(&self, watch: Option<i64>, id: u64, root: &Path) -> Option<Vec<String>> {
        let plan = {
            let jobs = self.0.lock().expect("Doctor jobs");
            let job = jobs.by_scope.get(&watch)?;
            let status = job.run.status.lock().expect("Doctor run status");
            if status.id != id || status.phase != Phase::Review {
                return None;
            }
            job.plan.clone()?
        };
        let mut paths: Vec<_> = plan
            .tracks
            .iter()
            .filter(|item| item.duplicate_of.is_some())
            .map(|item| {
                item.song
                    .path
                    .strip_prefix(root)
                    .unwrap_or(&item.song.path)
                    .display()
                    .to_string()
            })
            .collect();
        paths.sort_unstable();
        Some(paths)
    }

    pub fn quarantine_preview(
        &self,
        watch: Option<i64>,
        id: u64,
        root: &Path,
    ) -> Option<Vec<files::QuarantinePreview>> {
        let jobs = self.0.lock().expect("Doctor jobs");
        let run = quarantine_run(&jobs, watch, id).ok()?;
        let songs = run.quarantine.lock().expect("Doctor quarantine");
        Some(songs.iter().map(|song| song.preview(root)).collect())
    }

    pub fn delete_quarantine(&self, watch: Option<i64>, id: u64, root: &Path) -> Result<Status> {
        let jobs = self.0.lock().expect("Doctor jobs");
        let run = quarantine_run(&jobs, watch, id)?;
        if jobs
            .by_scope
            .values()
            .any(|job| job.run.status.lock().expect("Doctor run status").phase == Phase::Optimizing)
        {
            bail!("Wait for Doctor to finish optimizing before deleting quarantined songs.");
        }
        let mut songs = run.quarantine.lock().expect("Doctor quarantine");
        songs.retain_mut(|song| match song.delete(root) {
            Ok(()) => {
                run.update(|status| {
                    status.quarantined -= 1;
                    status.deleted += 1;
                });
                false
            }
            Err(error) => {
                run.error(None, error);
                true
            }
        });
        Ok(run.snapshot())
    }

    pub fn queue_analysis(
        &self,
        options: Options,
        watch: Option<i64>,
        name: String,
    ) -> Result<Status> {
        let mut jobs = self.0.lock().expect("Doctor jobs");
        if jobs.by_scope.get(&watch).is_some_and(|job| {
            job.run
                .status
                .lock()
                .expect("Doctor run status")
                .phase
                .is_active()
        }) {
            bail!("Doctor is already running for this scope");
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        jobs.sequence = now.max(jobs.sequence + 1);
        jobs.latest = watch;
        let status = Status {
            id: jobs.sequence,
            watch,
            options: Some(options.clone()),
            phase: Phase::QueuedAnalysis,
            ..Status::default()
        };
        let previous = jobs.by_scope.insert(
            watch,
            Job {
                run: Run {
                    status: Arc::new(Mutex::new(status.clone())),
                    ..Run::default()
                },
                name,
                pending: Some(Work::Analyze(options)),
                plan: None,
            },
        );
        if let Some(previous) = &previous {
            jobs.open
                .remove(&previous.run.status.lock().expect("Doctor run status").id);
        }
        jobs.open.insert(status.id, watch);
        jobs.queue.push_back(watch);
        drop(jobs);
        drop(previous);
        Ok(status)
    }

    pub fn queue_optimization(&self, id: u64, watch: Option<i64>) -> Result<Status> {
        let mut jobs = self.0.lock().expect("Doctor jobs");
        let job = jobs
            .by_scope
            .get_mut(&watch)
            .context("This analysis has expired. Analyze the library again.")?;
        let mut status = job.run.status.lock().expect("Doctor run status");
        if status.phase != Phase::Review || status.id != id {
            bail!("This analysis has expired. Analyze the library again.");
        }
        job.pending = Some(Work::Optimize(
            job.plan.take().context("No analysis to optimize")?,
        ));
        status.phase = Phase::QueuedOptimization;
        let snapshot = status.clone();
        drop(status);
        jobs.latest = watch;
        jobs.queue.push_back(watch);
        Ok(snapshot)
    }

    pub fn stop(&self, id: u64) -> bool {
        let mut jobs = self.0.lock().expect("Doctor jobs");
        let Some(&watch) = jobs.open.get(&id) else {
            return false;
        };
        let job = jobs.by_scope.get_mut(&watch).expect("open Doctor job");
        let mut status = job.run.status.lock().expect("Doctor run status");
        match status.phase {
            Phase::Analyzing | Phase::Optimizing => {
                status.stopping = true;
                job.run.cancel.cancel();
            }
            Phase::QueuedAnalysis | Phase::QueuedOptimization | Phase::Review => {
                status.phase = Phase::Cancelled;
                job.run.cancel.cancel();
                let pending = job.pending.take();
                let plan = job.plan.take();
                drop(status);
                jobs.open.remove(&id);
                jobs.queue.retain(|scope| *scope != watch);
                drop(jobs);
                drop((pending, plan));
            }
            _ => return false,
        }
        true
    }

    pub(super) async fn run_next(
        &self,
        library: &Library,
        catalog: &mut Catalog,
        store: &Store,
    ) -> bool {
        let (watch, run, work) = {
            let mut jobs = self.0.lock().expect("Doctor jobs");
            let Some(watch) = jobs.queue.pop_front() else {
                return false;
            };
            let job = jobs.by_scope.get_mut(&watch).expect("queued Doctor job");
            let work = job.pending.take().expect("queued Doctor work");
            job.run.update(|status| {
                status.phase = match work {
                    Work::Analyze(_) => Phase::Analyzing,
                    Work::Optimize(_) => Phase::Optimizing,
                };
            });
            (watch, job.run.clone(), work)
        };

        let result = match work {
            Work::Analyze(options) => {
                analyze(library.root.clone(), store, watch, options, run.clone())
                    .await
                    .map(Some)
            }
            Work::Optimize(plan) => {
                files::optimize(&library.root, &plan, &run, catalog, store).await;
                Ok(None)
            }
        };

        let (mut plan, failed) = match result {
            Ok(plan) => (plan, false),
            Err(error) => {
                if !run.cancel.is_cancelled() {
                    run.error(None, error);
                }
                (None, true)
            }
        };
        let mut jobs = self.0.lock().expect("Doctor jobs");
        let mut status = run.status.lock().expect("Doctor run status");
        status.phase = if run.cancel.is_cancelled() {
            Phase::Cancelled
        } else if failed {
            Phase::Failed
        } else if status.planned != 0
            && let Some(plan) = plan.take()
        {
            let job = jobs.by_scope.get_mut(&watch).expect("running Doctor job");
            job.plan = Some(Arc::new(plan));
            Phase::Review
        } else {
            Phase::Complete
        };
        status.stopping = false;
        if !status.phase.is_open() {
            jobs.open.remove(&status.id);
        }
        true
    }
}

fn quarantine_run(jobs: &Jobs, watch: Option<i64>, id: u64) -> Result<&Run> {
    let run = &jobs
        .by_scope
        .get(&watch)
        .context("Doctor run has expired.")?
        .run;
    let status = run.status.lock().expect("Doctor run status");
    if status.id != id || !matches!(status.phase, Phase::Complete | Phase::Cancelled) {
        bail!("This Doctor run is unavailable for quarantine review.");
    }
    Ok(run)
}

async fn analyze(
    root: PathBuf,
    store: &Store,
    watch: Option<i64>,
    options: Options,
    run: Run,
) -> Result<plan::Plan> {
    let selected = match watch {
        Some(id) => {
            let tracks = tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return Err(Cancelled.into()),
                tracks = store.tracks(id, false) => tracks?,
            };
            Some(tracks.into_iter().filter_map(|track| track.path).collect())
        }
        None => None,
    };
    let retries = if options.cover || options.lyrics {
        store.doctor_sidecar_retries().await?
    } else {
        Default::default()
    };
    tokio::task::spawn_blocking(move || plan::analyze(&root, options, &run, selected, &retries))
        .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stopping_queued_work_keeps_other_scopes_in_order() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::open(temp.path()).await?;
        let settings = DownloadSettings::new("mp3", crate::settings::DEFAULT_LAYOUT.into())?;
        let library = Library::new(temp.path().join("music"), settings)?;
        let mut catalog = Catalog::new()?;
        let doctor = Doctor::default();
        let options = Options::new("keep", "", String::new(), false, false, false, false)?;
        let first = doctor.queue_analysis(options.clone(), Some(1), "Artist".into())?;
        let stopped = doctor.queue_analysis(options.clone(), Some(2), "Album".into())?;
        let last = doctor.queue_analysis(options.clone(), None, "Full library".into())?;
        assert!(
            doctor
                .queue_analysis(options, Some(1), "Artist".into())
                .is_err()
        );

        assert!(doctor.stop(stopped.id));
        assert!(doctor.scoped_status(Some(2)).phase == Phase::Cancelled);
        assert_eq!(
            doctor
                .open_runs()
                .iter()
                .map(|run| run.id)
                .collect::<Vec<_>>(),
            [first.id, last.id]
        );

        assert!(doctor.run_next(&library, &mut catalog, &store).await);
        assert!(doctor.scoped_status(Some(1)).phase == Phase::Complete);
        assert!(doctor.scoped_status(None).phase == Phase::QueuedAnalysis);
        assert!(doctor.run_next(&library, &mut catalog, &store).await);
        assert!(doctor.scoped_status(None).phase == Phase::Complete);
        assert!(!doctor.run_next(&library, &mut catalog, &store).await);
        assert!(doctor.open_runs().is_empty());
        Ok(())
    }
}
