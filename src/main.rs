#![forbid(unsafe_code)]
#![recursion_limit = "256"]

mod catalog;
mod cookies;
mod navidrome;
mod recommendations;
mod settings;
mod store;
mod web;
mod worker;

use std::{env, fs::OpenOptions, path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use tokio::{net::TcpListener, sync::Notify};
use web::App;

fn setting(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow::anyhow!("Read system randomness: {error}"))?;
    Ok(bytes)
}

#[tokio::main]
async fn main() -> Result<()> {
    let data = PathBuf::from(setting("DATA_DIR", "/data"));
    std::fs::create_dir_all(&data).context("Create data directory")?;
    let worker_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.join("worker.lock"))
        .context("Open worker lock")?;
    fs2::FileExt::try_lock_exclusive(&worker_lock)
        .context("Another Audio Audit process is already using this data directory")?;

    let store = store::Store::open(&data).await?;
    let cookies = cookies::YouTubeCookies::new(&data);
    let library = worker::Library::new(
        PathBuf::from(setting("MUSIC_DIR", "/music")),
        store.download_settings().await?,
    )?
    .with_youtube_cookies(cookies.clone());
    let wake = Arc::new(Notify::new());
    let doctor = worker::doctor::Doctor::default();
    let doctor_wake = Arc::new(Notify::new());
    let direct = worker::direct::DirectDownloads::default();
    let watch_activity = worker::activity::WatchActivity::default();
    let usage = worker::usage::LibraryUsage::new(library.root.clone());
    let app = App {
        auth: web::Auth::new()?,
        navidrome: navidrome::Navidrome::new(&store).await?,
        providers: recommendations::providers::Providers::new(store.clone())?,
        rec_wake: Arc::new(Notify::new()),
        store: store.clone(),
        wake: wake.clone(),
        music_root: library.root.clone(),
        doctor: doctor.clone(),
        doctor_wake: doctor_wake.clone(),
        direct: direct.clone(),
        watch_activity: watch_activity.clone(),
        library: library.clone(),
        cookies,
        usage: usage.clone(),
        playback: worker::playback::Playback::new(library.root.clone()),
    };
    let listener = TcpListener::bind(setting("LISTEN_ADDR", "0.0.0.0:8080")).await?;
    let usage_task = tokio::spawn(usage.record_history(store.clone()));
    let (watch_catalog, doctor_catalog, direct_catalog) = (
        catalog::Catalog::new()?,
        catalog::Catalog::new()?,
        catalog::Catalog::new()?,
    );
    let mut worker = tokio::spawn(worker::run(
        store.clone(),
        wake,
        watch_catalog,
        library.clone(),
        watch_activity,
    ));
    let mut doctor_worker = tokio::spawn(worker::run_doctor(
        store.clone(),
        doctor_wake,
        doctor_catalog,
        library.clone(),
        doctor,
    ));
    let mut direct_worker = tokio::spawn(direct.run(store, library, direct_catalog));
    let rec_worker = tokio::spawn(recommendations::run(app.clone()));
    let server = axum::serve(listener, web::router(app)).with_graceful_shutdown(shutdown());
    let result = tokio::select! {
        result = server => result.context("Run the web server"),
        result = &mut worker => {
            result.context("Scan worker exited")?;
            anyhow::bail!("Scan worker stopped unexpectedly");
        }
        result = &mut doctor_worker => {
            result.context("Doctor worker exited")?;
            anyhow::bail!("Doctor worker stopped unexpectedly");
        }
        result = &mut direct_worker => {
            result.context("Direct download worker exited")?;
            anyhow::bail!("Direct download worker stopped unexpectedly");
        }
    };
    for worker in [&worker, &doctor_worker, &direct_worker] {
        worker.abort();
    }
    rec_worker.abort();
    let _ = rec_worker.await;
    usage_task.abort();
    let _ = worker.await;
    let _ = doctor_worker.await;
    let _ = direct_worker.await;
    let _ = usage_task.await;
    drop(worker_lock);
    result
}

async fn shutdown() {
    #[cfg(unix)]
    {
        if let Ok(mut signals) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = signals.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
