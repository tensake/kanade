mod files;
mod plan;
mod refine;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::Library;
use crate::{
    catalog::Catalog,
    settings::{AudioFormat, DownloadSettings},
    store::Store,
};

#[derive(Clone, Default)]
pub struct Doctor(Arc<Mutex<Job>>);

#[derive(Default)]
struct Job {
    status: Status,
    pending: Option<Work>,
    plan: Option<plan::Plan>,
}

enum Work {
    Analyze(Options),
    Optimize(plan::Plan),
}

#[derive(Clone)]
pub struct Options {
    format: Option<AudioFormat>,
    bitrate: Option<u16>,
    layout: Option<String>,
    cover: bool,
    lyrics: bool,
    deduplicate: bool,
}

// Record the requested bitrate so a variable-rate encoder is not applied repeatedly.
fn bitrate_encoder(rate: u16) -> String {
    format!("Audio Audit ({rate} kbps)")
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
        let keep = format == "keep";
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
    pub phase: Phase,
    pub analyzed: usize,
    pub songs: usize,
    pub albums: usize,
    pub artists: usize,
    pub planned: usize,
    pub planned_albums: usize,
    pub optimized: usize,
    pub missing_tags: usize,
    pub duplicates: usize,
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
}

#[derive(Default, Serialize)]
pub struct Overview {
    pub songs: usize,
    pub albums: usize,
    pub artists: usize,
    pub unreadable: usize,
}

impl Doctor {
    pub async fn overview(root: PathBuf) -> Result<Overview> {
        tokio::task::spawn_blocking(move || plan::overview(&root)).await?
    }

    pub fn status(&self) -> Status {
        self.0.lock().expect("Doctor state").status.clone()
    }

    fn update(&self, update: impl FnOnce(&mut Status)) {
        update(&mut self.0.lock().expect("Doctor state").status);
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

    pub fn queue_analysis(&self, options: Options) -> Result<Status> {
        let mut job = self.0.lock().expect("Doctor state");
        if matches!(
            job.status.phase,
            Phase::QueuedAnalysis
                | Phase::Analyzing
                | Phase::QueuedOptimization
                | Phase::Optimizing
        ) {
            bail!("Doctor is already running");
        }
        job.plan = None;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        job.status = Status {
            id: now.max(job.status.id + 1),
            phase: Phase::QueuedAnalysis,
            ..Status::default()
        };
        job.pending = Some(Work::Analyze(options));
        Ok(job.status.clone())
    }

    pub fn queue_optimization(&self, id: u64) -> Result<Status> {
        let mut job = self.0.lock().expect("Doctor state");
        if job.status.phase != Phase::Review || job.status.id != id {
            bail!("This analysis has expired. Analyze the library again.");
        }
        let plan = job.plan.take().context("No analysis to optimize")?;
        job.status.phase = Phase::QueuedOptimization;
        job.pending = Some(Work::Optimize(plan));
        Ok(job.status.clone())
    }

    pub(super) async fn run_next(
        &self,
        library: &Library,
        catalog: &mut Catalog,
        store: &Store,
    ) -> bool {
        let pending = self.0.lock().expect("Doctor state").pending.take();
        let result = match pending {
            Some(Work::Analyze(options)) => {
                self.update(|status| status.phase = Phase::Analyzing);
                let root = library.root.clone();
                let doctor = self.clone();
                match tokio::task::spawn_blocking(move || plan::analyze(&root, options, &doctor))
                    .await
                {
                    Ok(Ok(plan)) => {
                        let mut job = self.0.lock().expect("Doctor state");
                        job.status.phase = if job.status.planned == 0 {
                            Phase::Complete
                        } else {
                            Phase::Review
                        };
                        job.plan = Some(plan);
                        Ok(())
                    }
                    Ok(Err(error)) => Err(error),
                    Err(error) => Err(error.into()),
                }
            }
            Some(Work::Optimize(plan)) => {
                self.update(|status| status.phase = Phase::Optimizing);
                files::optimize(&library.root, plan, self, catalog, store).await;
                self.update(|status| status.phase = Phase::Complete);
                Ok(())
            }
            None => return false,
        };
        if let Err(error) = result {
            self.error(None, error);
            self.update(|status| status.phase = Phase::Failed);
        }
        true
    }
}
