pub mod model;
pub mod providers;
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
async fn library(app: &App, a: Option<&Settings>) -> Result<Pool> {
    let mut pool = Pool::default();
    if let Some(a) = a {
        let tracks = app
            .navidrome
            .recommendation_library(a, &app.music_root)
            .await?;
        let mut observed = vec![];
        for s in tracks {
            if s.last > 0 {
                observed.push((s.last, s.clone()));
            }
            pool.insert(s);
        }
        app.store
            .rec_append(owner(Some(a)), "navidrome".into(), observed)
            .await?;
    }
    for s in &app.usage.snapshot().await?.songs {
        pool.insert(local(s));
    }
    Ok(pool)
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
            .filter(|s| !s.artist.is_empty() && !history.blocked_artists.contains(&norm(&s.artist)))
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

async fn enqueue(app: &App, s: &Song) -> Result<u64> {
    let video = if s.video.is_empty() {
        app.providers
            .yt_match(s)
            .await?
            .context("Exact recording unavailable")?
            .video
    } else {
        s.video.clone()
    };
    ensure!(crate::catalog::source::video(&video), "Invalid video ID");
    let mut library = app.library.clone();
    library.configure(app.store.download_settings().await?);
    let (job, preview) = app
        .direct
        .preview(
            &format!("https://music.youtube.com/watch?v={video}"),
            &library,
        )
        .await?;
    confirm_recording(&app.direct, job, &preview, s, &video)
}
pub(crate) fn confirm_recording(
    direct: &crate::worker::direct::DirectDownloads,
    job: u64,
    preview: &crate::worker::direct::Preview,
    s: &Song,
    video: &str,
) -> Result<u64> {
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
    direct.confirm(job)?;
    Ok(job)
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
    let mut changed = false;
    let mut scan = false;
    let mut remaining = 2;
    for s in &mut j.playlist.tracks {
        if let Some(i) = base.find(s).filter(|&i| base.songs[i].owned()) {
            let hit = &base.songs[i];
            if s.remote != hit.remote || s.local != hit.local {
                s.remote.clone_from(&hit.remote);
                s.local.clone_from(&hit.local);
                changed = true;
                j.synced = false;
            }
            if s.owned()
                && !s.acquisition.is_empty()
                && s.acquisition != "Available"
                && (a.is_none() || !s.remote.is_empty())
            {
                s.acquisition = "Available".into();
                s.job = None;
                changed = true;
            }
        }
        scan |= s.acquisition == "Scan requested";
        if !k.external() {
            continue;
        }
        if let Some(job) = s.job {
            let status = app
                .direct
                .activity()
                .into_iter()
                .find(|v| v.task.id == format!("download:{job}"))
                .map(|a| a.task.status)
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
                        "Scan requested"
                    } else {
                        "Awaiting library scan"
                    }
                    .into();
                }
                "Failed" | "Cancelled" | "Interrupted" | "Completed with errors" => s.job = None,
                _ => {}
            }
        }
        if !s.owned() && remaining > 0 && matches!(s.acquisition.as_str(), "Requested" | "Pending")
        {
            remaining -= 1;
            if config.acquire || s.acquisition == "Requested" {
                match enqueue(app, s).await {
                    Ok(id) => {
                        s.job = Some(id);
                        s.acquisition = "Queued".into()
                    }
                    Err(_) => s.acquisition = "Exact download unavailable".into(),
                }
            } else {
                s.acquisition.clear()
            }
            changed = true;
        }
    }
    if changed {
        app.store.rec_update(scope.into(), k, j).await?;
        j = app.store.rec_job(scope.into(), k).await?;
    }
    if let Some(a) = a {
        if scan {
            app.navidrome.scan_recommendations(a).await?;
            for s in &mut j.playlist.tracks {
                if s.acquisition == "Scan requested" {
                    s.acquisition = "Awaiting library scan".into();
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
                .filter_map(|s| (!s.remote.is_empty()).then_some(s.remote.as_str()))
                .collect::<Vec<_>>();
            if !ids.is_empty() || j.remote.is_some() {
                j.remote = Some(
                    app.navidrome
                        .sync_recommendation(
                            a,
                            &format!("Audio Audit · {}", k.name()),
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
    let mut history_checked = false;
    for k in KINDS {
        let enabled = !c.disabled.contains(k.key());
        let claim = app.store.rec_claim(scope.clone(), k, enabled).await?;
        let job = app.store.rec_job(scope.clone(), k).await?;
        let pending = job.generation > 0
            && ((!job.synced && a.is_some())
                || job.playlist.tracks.iter().any(|s| {
                    s.job.is_some()
                        || matches!(
                            s.acquisition.as_str(),
                            "Pending" | "Requested" | "Scan requested" | "Awaiting library scan"
                        )
                }));
        if !claim && !pending {
            continue;
        }
        if claim && !history_checked && c.listenbrainz && !c.username.is_empty() {
            history_checked = true;
            if app
                .providers
                .sync_history(&scope, &c.username)
                .await
                .is_err()
            {
                eprintln!("ListenBrainz history unavailable; using previously imported listens");
            }
        }
        if base.is_none() {
            match library(app, a).await {
                Ok(pool) => {
                    base = Some(
                        app.store
                            .recommendation_profile(
                                scope.clone(),
                                format!("lb:{}", c.username),
                                pool,
                                now(),
                            )
                            .await?,
                    );
                }
                Err(e) => {
                    if claim {
                        app.store.rec_failed(scope.clone(), k).await?
                    }
                    return Err(e);
                }
            }
        }
        let base = base.as_ref().unwrap();
        if claim && let Err(e) = generate_one(app, a, &scope, &c, k, base).await {
            eprintln!("Generate {}: {e}", k.name());
            app.store.rec_failed(scope.clone(), k).await?;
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
