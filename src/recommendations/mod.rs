mod matching;
pub mod model;
pub mod providers;
pub(crate) mod trials;
use crate::{navidrome::Settings, web::App, worker::usage::LibrarySong};
use anyhow::{Context, Result, ensure};
use chrono::{Datelike, Local, TimeZone};
use model::*;
use providers::{CandidateProvider, Source};
use std::{
    collections::{BTreeSet, HashMap},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn owner(settings: Option<&Settings>) -> String {
    settings
        .map(|a| serde_json::to_string(&(&a.url, &a.username)).unwrap())
        .unwrap_or_else(|| "local".into())
}
pub fn next(c: &Config, at: i64) -> i64 {
    let date = Local
        .timestamp_opt(at, 0)
        .single()
        .expect("valid current time")
        .date_naive();
    let offset = if c.days == 7 {
        (7 - date.weekday().num_days_from_monday()) % 7
    } else {
        c.days as u32
    };
    let mut day = date + chrono::Days::new(offset.into());
    loop {
        let time = day.and_hms_opt(c.hour as u32, 0, 0).unwrap();
        if let Some(d) = Local.from_local_datetime(&time).earliest()
            && d.timestamp() > at
        {
            return d.timestamp();
        }
        day = day + chrono::Days::new(if c.days == 7 { 7 } else { 1 });
    }
}
pub fn local(s: &LibrarySong) -> Song {
    Song {
        title: s.title.clone(),
        artist: s.artist.clone(),
        album: s.album.clone(),
        local: s.url.clone(),
        duration: s.duration,
        mbid: s.recording_id.clone(),
        artist_mbid: s.artist_id.clone(),
        isrc: s.isrc.clone(),
        genre: s.genre.clone(),
        ..Default::default()
    }
}
pub(crate) fn match_collection(tracks: &mut [Song], candidates: Vec<Song>) {
    let mut pool = Pool::default();
    for candidate in candidates {
        pool.insert(candidate);
    }
    for song in tracks {
        if let Some(index) = pool.find(song) {
            song.absorb(&pool.songs[index]);
        }
    }
}
const NAVIDROME_NOT_CONNECTED: &str =
    "Navidrome is not connected. Connect it in Settings → Navidrome.";
const NAVIDROME_UNAVAILABLE: &str =
    "Navidrome is unreachable or its library could not be loaded. Check Settings → Navidrome.";
const GENERATION_FAILED: &str = "Generation failed. Will retry.";
pub(crate) const SHARED_LIBRARY_REQUIRED: &str =
    "Enable Report Real Path and use the same music folder as Navidrome";

async fn navidrome_library(
    app: &App,
    account: Option<&Settings>,
) -> Result<Vec<Song>, &'static str> {
    let account = account.ok_or(NAVIDROME_NOT_CONNECTED)?;
    app.navidrome
        .recommendation_library(account, &app.music_root)
        .await
        .map_err(|error| {
            eprintln!("Load Navidrome library for recommendations: {error}");
            NAVIDROME_UNAVAILABLE
        })
}

async fn profile(
    app: &App,
    scope: &str,
    config: &Config,
    pool: Pool,
    observed: Vec<(i64, Song)>,
) -> Result<Pool> {
    if config.listenbrainz
        && !config.username.is_empty()
        && app
            .providers
            .sync_history(scope, &config.username)
            .await
            .is_err()
    {
        eprintln!("ListenBrainz history unavailable; using previously imported listens");
    }
    app.store
        .rec_append(scope.into(), "navidrome".into(), observed)
        .await?;
    app.store
        .recommendation_profile(scope.into(), format!("lb:{}", config.username), pool, now())
        .await
}

pub(crate) fn apply_events(
    pool: &mut Pool,
    events: impl IntoIterator<Item = Result<(i64, Song)>>,
    at: i64,
) -> Result<()> {
    let mut counts = HashMap::<usize, u32>::new();
    let mut seen = HashMap::new();
    for event in events {
        let (ts, mut s) = event?;
        if ts > at || ts <= 0 {
            continue;
        }
        let i = pool
            .find(&s)
            .or_else(|| {
                let key = s.aliases().pop()?;
                let indices = pool.index.get(&key)?;
                if indices.len() == 1 && s.mbid.is_empty() && s.duration == 0 && s.album.is_empty()
                {
                    Some(indices[0])
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                s.local.clear();
                s.remote.clear();
                s.plays = 1;
                pool.insert(s)
            });
        if seen.insert(i, ts) == Some(ts) {
            continue;
        }
        let song = &mut pool.songs[i];
        song.last = song.last.max(ts);
        song.effective += decay(at - ts);
        *song.months.entry(month(ts)).or_default() += 1;
        *counts.entry(i).or_default() += 1;
    }
    for (i, count) in counts {
        pool.songs[i].plays = pool.songs[i].plays.max(count)
    }
    Ok(())
}

async fn generate_one(
    app: &App,
    account: Option<&Settings>,
    scope: &str,
    config: &Config,
    k: Kind,
    base: &Pool,
) -> Result<()> {
    let mut pool = base.clone();
    let at = now();
    let taste = Taste::build(&pool.songs, at);
    let history = app
        .store
        .rec_history(scope.into(), k, config.cooldown)
        .await?;
    if k.external() {
        let mut seeds: Vec<_> = pool
            .songs
            .iter()
            .filter(|s| {
                !s.artist.is_empty()
                    && !config.artist_blacklisted(&s.artist)
                    && !history.blocked_artists.contains(&norm(&s.artist))
            })
            .collect();
        seeds.sort_by(|a, b| {
            let weight = |s: &Song| {
                taste.affinity(s)
                    + s.effective.ln_1p()
                    + f64::from(s.favourite) * 3.
                    + f64::from(s.plays).ln_1p()
            };
            weight(b)
                .total_cmp(&weight(a))
                .then_with(|| a.title.cmp(&b.title))
        });
        let mut used = BTreeSet::new();
        let seeds: Vec<_> = seeds
            .into_iter()
            .filter(|s| used.insert(norm(&s.artist)))
            .take(4)
            .cloned()
            .collect();
        let mut success = false;
        let mut failed = false;
        for (n, seed) in seeds.into_iter().enumerate() {
            for p in Source::enabled(config) {
                match p.candidates(&app.providers, &seed, k, config).await {
                    Ok(songs) => {
                        success |= !songs.is_empty();
                        for (i, mut s) in songs.into_iter().enumerate() {
                            if s.matches(&seed) {
                                continue;
                            }
                            s.relevance = (1. + taste.affinity(&seed).ln_1p())
                                / (1. + 0.15 * i as f64)
                                / (1. + 0.2 * n as f64);
                            s.relevance *= 1.
                                + 0.05
                                    * f64::from(
                                        history
                                            .provider_engagement
                                            .get(p.name())
                                            .copied()
                                            .unwrap_or(0),
                                    )
                                    .ln_1p()
                                    .min(4.);
                            s.sources.insert(p.name().into());
                            if s.reasons.is_empty() {
                                s.reasons.insert(p.reason(&seed));
                            }
                            pool.insert(s);
                        }
                    }
                    Err(_) => failed = true,
                }
            }
        }
        if failed && !success && app.store.rec_job(scope.into(), k).await?.generation > 0 {
            anyhow::bail!("Recommendation providers unavailable")
        }
    }
    if matches!(k, Kind::Library | Kind::Gems) && config.listenbrainz {
        let _ = app.providers.popularity(&mut pool.songs).await;
    }
    if matches!(k, Kind::Library | Kind::Gems) && config.deezer {
        let _ = app.providers.library_popularity(&mut pool.songs).await;
    }
    let mut playlist = generate(k, &pool, &taste, &history, config, at);
    for s in &mut playlist.tracks {
        if !s.owned() && config.acquire && k.external() {
            s.acquisition = "Pending".into()
        }
    }
    ensure!(
        owner(app.navidrome.recommendation_account().await.as_deref()) == owner(account),
        "Account changed"
    );
    app.store
        .rec_publish(scope.into(), k, &playlist, next(config, at))
        .await
}

const NO_VERIFIED_RECORDING: &str = "No verified recording found";
const YOUTUBE_SEARCH_FAILED: &str = "YouTube Music search failed";
const YOUTUBE_RECORDING_FAILED: &str = "Matched recording could not be opened";
pub(crate) const SCAN_REQUESTED: &str = "Scan requested";
pub(crate) const AWAITING_SCAN: &str = "Awaiting library scan";
const SCAN_MISSED: &str = "Not found in Navidrome after scan";

// A scan may finish asynchronously, or Navidrome may never expose this file.
// Persist the schedule with the playlist so restarts don't reset the retry budget.
fn scan_missed(song: &mut Song, at: i64) {
    let misses = song.scan_retry.as_ref().map_or(0, |retry| retry.misses);
    if let Some(delay) = [120, 600].get(usize::from(misses)) {
        song.scan_retry = Some(ScanRetry {
            misses: misses + 1,
            retry_at: at + delay,
        });
    } else {
        song.scan_retry = None;
        song.acquisition = SCAN_MISSED.into();
    }
}

fn needs_check(song: &Song, at: i64) -> bool {
    song.job.is_some()
        || match song.acquisition.as_str() {
            AWAITING_SCAN => song
                .scan_retry
                .as_ref()
                .is_none_or(|retry| retry.retry_at <= at),
            "Pending" | "Requested" | SCAN_REQUESTED => true,
            _ => false,
        }
}

enum TrialFailure {
    NoMatch,
    Search(anyhow::Error),
    Prepare(anyhow::Error),
}

impl std::fmt::Display for TrialFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.status())?;
        match self {
            Self::NoMatch => Ok(()),
            Self::Search(error) | Self::Prepare(error) => write!(f, ": {error:#}"),
        }
    }
}

impl TrialFailure {
    fn status(&self) -> &'static str {
        match self {
            Self::NoMatch => NO_VERIFIED_RECORDING,
            Self::Search(_) => YOUTUBE_SEARCH_FAILED,
            Self::Prepare(_) => YOUTUBE_RECORDING_FAILED,
        }
    }
}

pub(crate) fn terminal_match_status(status: &str) -> bool {
    matches!(
        status,
        "Exact download unavailable"
            | NO_VERIFIED_RECORDING
            | YOUTUBE_SEARCH_FAILED
            | YOUTUBE_RECORDING_FAILED
            | SCAN_MISSED
    )
}

struct PreparedRecording {
    video: String,
    audio: String,
    download: Option<crate::worker::direct::PlannedTrack>,
}

async fn prepare_track(
    app: &App,
    scope: &str,
    kind: Kind,
    song: &Song,
    library: &crate::worker::Library,
    settings: &crate::settings::DownloadSettings,
) -> std::result::Result<PreparedRecording, TrialFailure> {
    let candidates = if crate::catalog::source::video(&song.video) {
        vec![song.clone()]
    } else {
        app.providers
            .yt_matches(song)
            .await
            .map_err(TrialFailure::Search)?
    };
    let mut failure = TrialFailure::NoMatch;
    for candidate in candidates.into_iter().take(3) {
        match prepare_recording(app, scope, kind, candidate, library, settings).await {
            Ok(recording) => return Ok(recording),
            Err(error) => failure = TrialFailure::Prepare(error),
        }
    }
    Err(failure)
}

async fn prepare_recording(
    app: &App,
    scope: &str,
    kind: Kind,
    candidate: Song,
    library: &crate::worker::Library,
    settings: &crate::settings::DownloadSettings,
) -> Result<PreparedRecording> {
    let video = &candidate.video;
    let mut staged = library.clone();
    let prefix = trials::prefix(scope);
    let mut temporary = settings.clone();
    temporary.layout = format!("{prefix}/{video}/{}", temporary.layout);
    staged.configure(temporary.clone());
    let preview = app.direct.prepare_trial(video, &staged).await?;
    verify_recording(&preview, &candidate, video)?;
    let mut entry = preview
        .tracks
        .into_iter()
        .next()
        .context("No verified track")?;
    let item = &entry.item;
    let trial = crate::worker::direct::Trial {
        owner: scope.to_owned(),
        kind,
        layout: temporary.layout,
        destination: library.destination_stem(
            &item.album,
            &item.track,
            &item.artists,
            item.number,
        )?,
    };
    if let Some(existing) = &entry.existing_path {
        trial.record(&app.store, &staged, item, existing).await?;
        return Ok(PreparedRecording {
            video: candidate.video,
            audio: crate::worker::playback::audio_url(&library.root, existing)
                .context("Unsupported recording path")?,
            download: None,
        });
    }
    entry.trial = Some(trial);
    Ok(PreparedRecording {
        video: candidate.video,
        audio: String::new(),
        download: Some(entry),
    })
}
pub(crate) fn verify_recording(
    preview: &crate::worker::direct::Preview,
    s: &Song,
    video: &str,
) -> Result<()> {
    let [entry] = preview.tracks.as_slice() else {
        anyhow::bail!("Single recording required")
    };
    let verified = Song {
        video: entry.item.track.video.clone(),
        title: entry.item.track.title.clone(),
        artist: entry
            .item
            .artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        album: entry.item.album.title.clone(),
        duration: entry.item.track.duration.unwrap_or(0),
        ..Default::default()
    };
    ensure!(
        verified.video == video && s.matches(&verified),
        "Recording mismatch"
    );
    Ok(())
}
async fn reconcile(
    app: &App,
    a: Option<&Settings>,
    scope: &str,
    k: Kind,
    config: &Config,
    base: &Pool,
) -> Result<()> {
    let mut j = app.store.rec_job(scope.into(), k).await?;
    if j.generation == 0 {
        return Ok(());
    }
    let trials: std::collections::HashMap<_, _> = if k.external() {
        app.store
            .rec_trials(scope.into(), k)
            .await?
            .into_iter()
            .filter_map(|(path, _)| {
                let relative = std::path::Path::new(&path);
                let video = relative.iter().nth(2)?.to_str()?.to_owned();
                let url = crate::worker::playback::audio_url(
                    &app.music_root,
                    &app.music_root.join(relative),
                )?;
                Some((video, url))
            })
            .collect()
    } else {
        std::collections::HashMap::new()
    };
    let mut changed = false;
    let check_all = !j.synced;
    let at = now();
    let mut scan = false;
    for s in &mut j.playlist.tracks {
        if config.artist_blacklisted(&s.artist) {
            if s.acquisition != "Artist blocked" {
                s.acquisition = "Artist blocked".into();
                s.job = None;
                s.job_track = None;
                changed = true;
                j.synced = false;
            }
            continue;
        }
        if !check_all && !needs_check(s, at) {
            continue;
        }
        if s.matched_audio.is_empty()
            && let Some(audio) = trials.get(&s.video)
        {
            s.matched_audio.clone_from(audio);
            changed = true;
        }
        let mut existing = (!s.matched_audio.is_empty())
            .then(|| {
                base.songs
                    .iter()
                    .position(|song| song.local == s.matched_audio)
            })
            .flatten()
            .or_else(|| base.find(s).filter(|&i| base.songs[i].owned()));
        // Navidrome can report a virtual path. Use the file's actual tags, which
        // can differ from the provider's credits, only for a unique recording.
        if existing.is_none()
            && !s.matched_audio.is_empty()
            && let Ok(inventory) = app.usage.snapshot().await
            && let Some(file) = inventory
                .songs
                .iter()
                .find(|file| file.url == s.matched_audio)
        {
            existing = matching::file_match(&local(file), &base.songs);
        }
        let existing = existing.or_else(|| matching::library_match(s, &base.songs));
        if let Some(i) = existing {
            let hit = &base.songs[i];
            if s.remote != hit.remote || s.local != hit.local {
                s.remote.clone_from(&hit.remote);
                s.local.clone_from(&hit.local);
                changed = true;
                j.synced = false;
            }
            if !hit.remote_album.is_empty() && s.remote_album != hit.remote_album {
                s.remote_album.clone_from(&hit.remote_album);
                changed = true;
            }
            if s.art.is_empty() && !hit.art.is_empty() {
                s.art.clone_from(&hit.art);
                changed = true;
            }
            if s.rating != hit.rating
                || s.favourite != hit.favourite
                || s.temporary != hit.temporary
            {
                s.rating = hit.rating;
                s.favourite = hit.favourite;
                s.temporary = hit.temporary;
                changed = true;
            }
            if s.owned()
                && !s.acquisition.is_empty()
                && s.acquisition != "Available"
                && (a.is_none() || !s.remote.is_empty())
            {
                s.acquisition = "Available".into();
                s.scan_retry = None;
                s.job = None;
                s.job_track = None;
                changed = true;
            }
        }
        if s.acquisition == AWAITING_SCAN && needs_check(s, at) {
            scan_missed(s, at);
            changed = true;
        }
        scan |= s.acquisition == SCAN_REQUESTED;
        if !k.external() {
            continue;
        }
        if let Some(job) = s.job {
            let status = app
                .direct
                .track_status(job, s.job_track)
                .unwrap_or("Interrupted");
            if s.acquisition != status {
                s.acquisition = status.into();
                changed = true;
            }
            match status {
                "Complete" => {
                    scan = true;
                    s.job = None;
                    s.acquisition = if a.is_some() {
                        SCAN_REQUESTED
                    } else {
                        AWAITING_SCAN
                    }
                    .into();
                }
                "Interrupted" => {
                    s.acquisition = "Pending".into();
                    s.job = None;
                }
                "Failed" | "Cancelled" | "Completed with errors" => s.job = None,
                _ => {}
            }
            if s.job.is_none() {
                s.job_track = None;
                changed = true;
            }
        }
    }
    let playlist = format!("{scope}:{}", k.key());
    if k.external() && !app.direct.playlist_active(&playlist) {
        let mut acquisitions: Vec<usize> = j
            .playlist
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, song)| {
                !song.owned() && matches!(song.acquisition.as_str(), "Requested" | "Pending")
            })
            .map(|(index, _)| index)
            .collect();
        acquisitions.sort_by_key(|&index| {
            let song = &j.playlist.tracks[index];
            (song.acquisition != "Requested", song.video.is_empty())
        });
        if !acquisitions.is_empty() {
            let shared_library = base.songs.iter().any(|song| !song.local.is_empty());
            let settings = app.store.download_settings().await?;
            let mut library = app.library.clone();
            library.configure(settings.clone());
            app.store
                .rec_download_preparation(scope.into(), k, true)
                .await?;
            let mut tracks = Vec::new();
            let mut positions = Vec::new();
            for index in acquisitions {
                let s = &mut j.playlist.tracks[index];
                if !shared_library {
                    s.acquisition = SHARED_LIBRARY_REQUIRED.into();
                } else if config.acquire || s.acquisition == "Requested" {
                    match prepare_track(app, scope, k, s, &library, &settings).await {
                        Ok(recording) => {
                            s.video = recording.video;
                            s.matched_audio = recording.audio;
                            if let Some(track) = recording.download {
                                positions.push(index);
                                tracks.push(track);
                            } else {
                                scan = true;
                                s.acquisition = SCAN_REQUESTED.into();
                            }
                        }
                        Err(error) => {
                            eprintln!("Recommendation download for {}: {error}", s.title);
                            s.acquisition = error.status().into();
                        }
                    }
                } else {
                    s.acquisition.clear();
                }
                changed = true;
            }
            app.store
                .rec_download_preparation(scope.into(), k, false)
                .await?;
            if !tracks.is_empty() {
                let id = app.direct.queue_playlist(
                    playlist,
                    format!("{} · Downloads", k.name()),
                    settings,
                    tracks,
                )?;
                for (position, index) in positions.into_iter().enumerate() {
                    let song = &mut j.playlist.tracks[index];
                    song.job = Some(id);
                    song.job_track = Some(position);
                    song.acquisition = "Queued".into();
                }
            }
        }
    }
    if changed {
        app.store.rec_update(scope.into(), k, j).await?;
        j = app.store.rec_job(scope.into(), k).await?;
    }
    if let Some(a) = a {
        if scan {
            if let Err(error) = app.navidrome.scan_recommendations(a).await {
                eprintln!("Awaiting Navidrome's next library scan: {error}");
            }
            for s in &mut j.playlist.tracks {
                if s.acquisition == SCAN_REQUESTED {
                    s.acquisition = AWAITING_SCAN.into();
                    s.scan_retry = None;
                }
            }
            app.store.rec_update(scope.into(), k, j).await?;
            j = app.store.rec_job(scope.into(), k).await?;
        }
        if !j.synced {
            let ids = j
                .playlist
                .tracks
                .iter()
                .filter_map(|s| {
                    (!s.remote.is_empty() && !config.artist_blacklisted(&s.artist))
                        .then_some(s.remote.as_str())
                })
                .collect::<Vec<_>>();
            if !ids.is_empty() || j.remote.is_some() {
                j.remote = Some(
                    app.navidrome
                        .sync_recommendation(
                            a,
                            &format!("kanade · {}", k.name()),
                            j.remote.as_deref(),
                            &ids,
                        )
                        .await?,
                );
            }
            j.synced = true;
            app.store.rec_update(scope.into(), k, j).await?
        }
    }
    Ok(())
}
async fn tick(app: &App) -> Result<()> {
    let account = app.navidrome.recommendation_account().await;
    let a = account.as_deref();
    let scope = owner(a);
    let c = app.store.rec_config(scope.clone()).await?;
    let mut base = None;
    let mut observed = None;
    for k in KINDS {
        let enabled = !c.disabled.contains(k.key());
        let claim = app.store.rec_claim(scope.clone(), k, enabled).await?;
        let job = app.store.rec_job(scope.clone(), k).await?;
        let at = now();
        let pending = job.generation > 0
            && ((!job.synced && a.is_some())
                || job.playlist.tracks.iter().any(|s| {
                    (s.acquisition != "Artist blocked" && c.artist_blacklisted(&s.artist))
                        || needs_check(s, at)
                }));
        if !claim && !pending {
            continue;
        }
        if base.is_none() {
            base = Some(match navidrome_library(app, a).await {
                Ok(tracks) => {
                    let mut pool = Pool::default();
                    let mut listens = Vec::new();
                    for song in tracks {
                        if song.last > 0 {
                            listens.push((song.last, song.clone()));
                        }
                        pool.insert(song);
                    }
                    observed = Some(listens);
                    Ok(pool)
                }
                Err(message) => Err(message),
            });
        }
        let base = match base.as_mut().unwrap() {
            Ok(base) => base,
            Err(message) => {
                if claim {
                    app.store.rec_failed(scope.clone(), k, message).await?;
                }
                continue;
            }
        };
        // Playlist sync only needs the catalog. Import and replay listening
        // history once, on the first actual generation in this tick.
        if claim && let Some(listens) = observed.take() {
            *base = profile(app, &scope, &c, std::mem::take(base), listens).await?;
        }
        if claim
            && let Err(e) = async {
                let previous = app.store.rec_job(scope.clone(), k).await?;
                trials::review(
                    app,
                    a.context("Navidrome is required")?,
                    &scope,
                    k,
                    &c,
                    &previous.playlist,
                    base,
                )
                .await?;
                generate_one(app, a, &scope, &c, k, base).await
            }
            .await
        {
            eprintln!("Generate {}: {e}", k.name());
            app.store
                .rec_failed(scope.clone(), k, GENERATION_FAILED)
                .await?;
            continue;
        }
        if owner(app.navidrome.recommendation_account().await.as_deref()) != scope {
            break;
        }
        let current_config = app.store.rec_config(scope.clone()).await?;
        if let Err(e) = reconcile(app, a, &scope, k, &current_config, base).await {
            eprintln!("Synchronise {}: {e}", k.name())
        }
    }
    Ok(())
}
pub async fn run(app: App) {
    while let Err(error) = app.store.rec_recover().await {
        eprintln!("Recover recommendation jobs: {error}");
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    loop {
        if let Err(e) = tick(&app).await {
            eprintln!("Recommendation worker: {e}");
            let _ = app.store.rec_recover().await;
        }
        tokio::select! {_=tokio::time::sleep(Duration::from_secs(60))=>{},_=app.rec_wake.notified()=>{}}
    }
}

#[cfg(test)]
mod tests;
