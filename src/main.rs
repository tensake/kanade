#![forbid(unsafe_code)]
#![recursion_limit = "256"]

mod catalog;
mod cookies;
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
    let usage = worker::usage::LibraryUsage::new(library.root.clone());
    let app = App {
        store: store.clone(),
        wake: wake.clone(),
        music_root: library.root.clone(),
        doctor: doctor.clone(),
        cookies,
        usage: usage.clone(),
        playback: worker::playback::Playback::new(library.root.clone()),
    };
    let listener = TcpListener::bind(setting("LISTEN_ADDR", "0.0.0.0:8080")).await?;
    let usage_task = tokio::spawn(usage.record_history(store.clone()));
    let mut worker = tokio::spawn(worker::run(
        store,
        wake,
        catalog::Catalog::new()?,
        library,
        doctor,
    ));
    let server = axum::serve(listener, web::router(app)).with_graceful_shutdown(shutdown());
    let result = tokio::select! {
        result = server => result.context("Run the web server"),
        result = &mut worker => {
            result.context("Scan worker exited")?;
            anyhow::bail!("Scan worker stopped unexpectedly");
        }
    };
    worker.abort();
    usage_task.abort();
    let _ = worker.await;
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
