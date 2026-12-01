use crate::store::{AUTOMATIC_DOWNLOADING, AUTOMATIC_QUEUED, WatchTrack};

use super::*;

#[derive(Serialize)]
struct TrackStatus {
    id: i64,
    label: &'static str,
    tone: &'static str,
    downloadable: bool,
    error: Option<String>,
}

impl TrackStatus {
    fn new(track: &WatchTrack) -> (Self, Tone) {
        let installed = track.installed();
        let (label, tone, name) = match (track.job, installed, track.available, track.previous) {
            (2 | AUTOMATIC_DOWNLOADING, _, _, _) => ("Downloading", Tone::Info, "info"),
            (1 | AUTOMATIC_QUEUED, _, _, _) => ("Queued", Tone::Info, "info"),
            (_, true, _, _) => ("Installed", Tone::Success, "success"),
            (_, _, false, _) => ("Unavailable", Tone::Neutral, "neutral"),
            (_, _, _, true) => ("Missing", Tone::Warning, "warning"),
            _ => ("Not installed", Tone::Neutral, "neutral"),
        };
        (
            Self {
                id: track.id,
                label,
                tone: name,
                downloadable: !installed && track.available && track.job == 0,
                error: track.error.clone(),
            },
            tone,
        )
    }
}

async fn track_statuses(
    store: &Store,
    id: i64,
    include_metadata: bool,
) -> anyhow::Result<Vec<(WatchTrack, TrackStatus, Tone)>> {
    let tracks = store.tracks(id, include_metadata).await?;
    Ok(tokio::task::spawn_blocking(move || {
        tracks
            .into_iter()
            .map(|track| {
                let (status, tone) = TrackStatus::new(&track);
                (track, status, tone)
            })
            .collect()
    })
    .await?)
}

pub(super) async fn detail(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    let watch = match app.store.watch(id).await {
        Ok(Some(watch)) => watch,
        Ok(None) => return message(StatusCode::NOT_FOUND, theme, "This watch no longer exists."),
        Err(error) => return internal_error(error, theme),
    };
    let tracks = match track_statuses(&app.store, id, true).await {
        Ok(tracks) => tracks,
        Err(error) => return internal_error(error, theme),
    };
    Owner::new().with(|| {
        let name = watch_name(&watch);
        let source = Source::parse(&watch.url).ok();
        let kind = source.as_ref().map_or("Album", |source| watch_kind(Some(source)));
        let artist = kind == "Artist";
        let artwork = watch.artwork.or_else(|| tracks.iter().find_map(|(track, _, _)| track.cover.clone()));
        let empty = tracks.is_empty();
        let can_download = tracks.iter().any(|(_, status, _)| status.downloadable);
        let rows = tracks.into_iter().map(|(track, status, tone)| {
            let track_id = track.id;
            let title = track.title;
            let accessible_label = format!("Download {title}");
            let has_error = status.error.is_some();
            let duration = track.duration.map(|seconds| format!("{}:{:02}", seconds / 60, seconds % 60));
            view! {
                <li class="track-row" data-track-id=track_id.to_string()>
                    <span class="track-thumbnail">
                        {track.thumbnail.map(|url| view! {
                            <img src=url alt="" width="40" height="40" loading="lazy" referrerpolicy="no-referrer" />
                        })}
                    </span>
                    <span class="track-title" title=title>{title.clone()}</span>
                    <span class="track-artist" title=track.artist>{track.artist.clone()}</span>
                    {artist.then(|| view! { <span class="track-album" title=track.album>{track.album.clone()}</span> })}
                    <span class="track-duration">{duration}</span>
                    <span class="track-status" aria-live="polite"><Badge tone=tone>{status.label}</Badge></span>
                    <form class="track-download" method="post"
                        action=format!("/watches/{id}/tracks/{track_id}/download") hidden=!status.downloadable>
                        <Button kind=ButtonType::Submit variant=ButtonVariant::Outline icon=icon(DOWNLOAD)
                            accessible_label=accessible_label><span>"Download"</span></Button>
                    </form>
                    <div class="track-error" hidden=!has_error><Notice tone=Tone::Danger>{status.error}</Notice></div>
                </li>
            }
        }).collect_view();
        page(theme, "Watch details", "watches", view! {
            <main class="app-main watch-detail">
                <Link href="/watches".to_owned()>"All watches"</Link>
                <header class="watch-hero" data-kind=kind>
                    {artwork.map(|url| view! {
                        <img class="watch-hero-image" src=url alt="" width="1200" height="600"
                            fetchpriority="high" referrerpolicy="no-referrer" />
                    })}
                    <div class="watch-hero-content">
                        <span class="watch-hero-kind">{kind}</span>
                        <h1>{name}</h1>
                        {source.map(|source| view! {
                            <Link href=source.url() class="watch-source">"Open in YouTube Music"{icon(LINK_OUT).run()}</Link>
                        })}
                        <div class="watch-hero-actions">
                            <form method="get" action="/doctor">
                                <input type="hidden" name="scope" value=id.to_string() />
                                <Button kind=ButtonType::Submit icon=icon(DOCTOR)>"Run Doctor"</Button>
                            </form>
                            <form method="post" action=format!("/watches/{id}/tracks/download")>
                                <Button kind=ButtonType::Submit disabled=!can_download class="watch-download-all"
                                    icon=icon(DOWNLOAD)>"Download All"</Button>
                            </form>
                        </div>
                    </div>
                </header>
                <Section title="Songs" flush=true>
                    <div data-track-list=format!("/watches/{id}/tracks")>
                        {if empty {
                            view! {
                                <EmptyState title="No tracks yet" description="Tracks will appear after Audio Audit scans this watch." />
                            }.into_any()
                        } else {
                            view! { <ul class="track-rows" data-kind=kind role="list">{rows}</ul> }.into_any()
                        }}
                    </div>
                </Section>
            </main>
        }).into_response()
    })
}

pub(super) async fn download_all(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    if !same_site(&headers) {
        return message(
            StatusCode::FORBIDDEN,
            theme,
            "Submit the download from the watch page.",
        );
    }
    match app.store.queue_watch_tracks(id).await {
        Ok(count) => {
            if count > 0 {
                app.wake.notify_one();
            }
            Redirect::to(&format!("/watches/{id}")).into_response()
        }
        Err(error) => internal_error(error, theme),
    }
}

pub(super) async fn statuses(State(app): State<App>, Path(id): Path<i64>) -> Response {
    match track_statuses(&app.store, id, false).await {
        Ok(tracks) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(
                tracks
                    .into_iter()
                    .map(|(_, status, _)| status)
                    .collect::<Vec<_>>(),
            ),
        )
            .into_response(),
        Err(error) => {
            eprintln!("Read track status: {error:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub(super) async fn download(
    State(app): State<App>,
    Path((id, track)): Path<(i64, i64)>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    if !same_site(&headers) {
        return message(
            StatusCode::FORBIDDEN,
            theme,
            "Submit the download from the watch page.",
        );
    }
    match app.store.queue_track(id, track).await {
        Ok(true) => {
            app.wake.notify_one();
            Redirect::to(&format!("/watches/{id}")).into_response()
        }
        Ok(false) => message(
            StatusCode::NOT_FOUND,
            theme,
            "This track is unavailable for download.",
        ),
        Err(error) => internal_error(error, theme),
    }
}
