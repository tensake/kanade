use std::sync::Arc;

use super::*;
use crate::worker::{
    activity::TaskStatus,
    direct::{DownloadActivity, Preview},
    doctor::RunSummary,
};

#[derive(Deserialize)]
pub(super) struct Lookup {
    url: String,
}

#[derive(Deserialize)]
pub(super) struct Confirmation {
    preview: u64,
}

fn render(
    theme: ThemeId,
    watches: Option<&[Watch]>,
    input: String,
    preview: Option<(u64, Arc<Preview>)>,
    error: Option<String>,
) -> Html<String> {
    Owner::new().with(|| {
        let review = preview.map(|(id, preview)| {
            let existing = preview.tracks.iter().filter(|track| track.existing).count();
            let to_install = preview.tracks.len() - existing;
            let format = preview.settings.format.extension().to_ascii_uppercase();
            let sidecars = match (preview.settings.sidecars.lyrics, preview.settings.sidecars.cover) {
                (true, true) => "Lyrics and covers",
                (true, false) => "Lyrics",
                (false, true) => "Covers",
                (false, false) => "Audio only",
            };
            let tracks = preview.tracks.iter().map(|track| {
                let video = super::player::video_thumbnail(&track.item.track.video);
                let primary = track.item.album.thumbnail.as_ref().or(track.item.album.cover.as_ref()).map(ToString::to_string);
                let fallback = primary.as_ref().and(video.clone());
                view! {
                <li>
                    <span class="direct-track-title">
                        <span class="track-thumbnail">
                            {primary.or(video).map(|src| view! {<img data-song-artwork="" data-video-artwork=fallback
                                src=src alt="" width="48" height="48" loading="lazy" referrerpolicy="no-referrer" />})}
                        </span>
                        <strong>{track.item.track.title.clone()}</strong>
                    </span>
                    <span>{track.item.album.title.clone()}</span>
                    <span>{if track.existing { "Already in library" } else { "Install" }}</span>
                </li>
            }}).collect_view();
            let warnings = preview.warnings.iter().cloned().map(|warning| view! { <li>{warning}</li> }).collect_view();
            view! {
                <Section title=preview.title.clone() class="direct-preview" flush=true>
                    <p>{format!("{to_install} to install · {existing} already in library · {format} · {sidecars}")}</p>
                    <p class="doctor-muted">"Folder layout " <code>{preview.settings.layout.clone()}</code></p>
                    <form method="post" action="/direct-download/install">
                        <input type="hidden" name="preview" value=id.to_string() />
                        <button class="ak-button" type="submit" data-nav-focus="" autofocus>"Install"</button>
                    </form>
                    {(!preview.warnings.is_empty()).then(|| view! { <ul class="direct-warnings">{warnings}</ul> })}
                    <div class="direct-track-scroll" tabindex="0" role="region" aria-label="Download preview tracks">
                        <ul class="direct-track-list" role="list">{tracks}</ul>
                    </div>
                </Section>
            }
        });
        page(theme, "Direct Download", NavPage::DirectDownload, watches, view! {
            <main class="app-main">
                <header class="page-heading"><h1>"Direct Download"</h1></header>
                <form method="post" action="/direct-download/preview" class="direct-lookup" data-direct-lookup="">
                    <Field label="YouTube link">
                        <input class="ak-input" name="url" type="text" inputmode="url" maxlength="2048"
                            autocomplete="off" spellcheck="false" required value=input
                            placeholder="Paste a song, artist, or official album link" />
                    </Field>
                    <Button kind=ButtonType::Submit>"Look up"</Button>
                </form>
                <p data-direct-looking="" class="doctor-muted" role="status" hidden=true>"Looking up on YouTube Music…"</p>
                {error.map(|error| view! { <Notice tone=Tone::Danger>{error}</Notice> })}
                {review}
                <sidebar::TaskActivity scope="download" />
            </main>
        })
    })
}

pub(super) async fn page_view(State(app): State<App>, headers: HeaderMap) -> Response {
    let watches = sidebar_watches(&app.store).await;
    render(
        theme(&headers),
        watches.as_deref(),
        String::new(),
        None,
        None,
    )
    .into_response()
}

pub(super) async fn preview(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<Lookup>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let theme = theme(&headers);
    let input = form.url.trim().chars().take(2048).collect::<String>();
    let watches = sidebar_watches(&app.store).await;
    let mut library = app.library.clone();
    let settings = match app.store.download_settings().await {
        Ok(settings) => settings,
        Err(error) => return internal_error(error, theme),
    };
    library.configure(settings);
    match app.direct.preview(&input, &library).await {
        Ok(preview) => {
            render(theme, watches.as_deref(), input, Some(preview), None).into_response()
        }
        Err(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            render(
                theme,
                watches.as_deref(),
                input,
                None,
                Some(format!("{error:#}").chars().take(600).collect()),
            ),
        )
            .into_response(),
    }
}

pub(super) async fn install(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<Confirmation>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match app.direct.confirm(form.preview) {
        Ok(()) => Redirect::to("/direct-download#download-activity").into_response(),
        Err(error) => {
            let watches = sidebar_watches(&app.store).await;
            (
                StatusCode::CONFLICT,
                render(
                    theme(&headers),
                    watches.as_deref(),
                    String::new(),
                    None,
                    Some(error.to_string()),
                ),
            )
                .into_response()
        }
    }
}

pub(super) async fn cancel(
    State(app): State<App>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    app.direct.cancel(id);
    Redirect::to("/direct-download#download-activity").into_response()
}

#[derive(Serialize)]
struct Activity {
    doctor: Vec<RunSummary>,
    downloads: Vec<DownloadActivity>,
    watcher: Option<TaskStatus>,
    recommendations: Vec<TaskStatus>,
}

pub(super) async fn activity(State(app): State<App>) -> Response {
    let settings = app.navidrome.recommendation_account().await;
    let recommendations = app
        .store
        .rec_activity(crate::recommendations::owner(settings.as_deref()))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(kind, status)| TaskStatus {
            id: format!("recommendation:{}", kind.key()),
            kind: "recommendation",
            title: kind.name().into(),
            href: format!("/discover#{}", kind.key()),
            status,
            done: 0,
            total: 0,
            fraction: None,
            detail: None,
        })
        .collect();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(Activity {
            doctor: app.doctor.open_runs(),
            downloads: app.direct.activity(),
            watcher: app.watch_activity.current(),
            recommendations,
        }),
    )
        .into_response()
}
