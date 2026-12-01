use aikyatchi::{Button, ButtonType, Checkbox, Field, Notice, ProgressBar, Section, Tone};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use leptos::prelude::*;
use serde::Deserialize;

use crate::{
    settings::AudioFormat,
    worker::doctor::{Doctor, Options},
};

use super::{App, internal_error, page, theme};

#[derive(Deserialize)]
pub(super) struct Configuration {
    format: String,
    bitrate: String,
    layout: String,
    sort: bool,
    cover: bool,
    lyrics: bool,
    deduplicate: bool,
}

#[derive(Deserialize)]
pub(super) struct Confirmation {
    id: u64,
}

pub(super) async fn library(State(app): State<App>, headers: HeaderMap) -> Response {
    let theme = theme(&headers);
    let settings = match app.store.download_settings().await {
        Ok(settings) => settings,
        Err(error) => return internal_error(error, theme),
    };
    Owner::new().with(|| page(theme, "Library", "library", view! {
        <main class="app-main" data-library-doctor="">
            <header class="page-heading"><h1>"Library"</h1></header>
            <dl class="library-stats" aria-label="Library totals" aria-busy="true" data-library-stats="">
                <div><dt>"Songs"</dt><dd data-library-count="songs">"—"</dd></div>
                <div><dt>"Albums"</dt><dd data-library-count="albums">"—"</dd></div>
                <div><dt>"Artists"</dt><dd data-library-count="artists">"—"</dd></div>
            </dl>
            <p class="doctor-muted" data-library-note="" role="status" hidden=true></p>
            <Section title="Library Doctor" class="doctor-section">
                <p class="doctor-intro">"Sort your music, repair covers and lyrics, and convert audio. Review the analysis before applying changes."</p>
                <form data-doctor-config="" class="ak-stack">
                    <fieldset class="doctor-fields" disabled=true>
                        <div class="doctor-formats">
                            <Field label="Output format">
                                <select name="format" class="ak-input">
                                    {AudioFormat::ALL.into_iter().map(|format| view! {
                                        <option value=format.extension() selected=format == AudioFormat::Mp3>{format.label()}</option>
                                    }).collect_view()}
                                    <option value="keep">"Keep original format"</option>
                                </select>
                            </Field>
                            <Field label="Target bitrate" hint="Applies to lossy formats. Automatic keeps audio already in the selected format." hint_id="doctor-bitrate-hint">
                                <select name="bitrate" class="ak-input" aria-describedby="doctor-bitrate-hint">
                                    <option value="">"Automatic"</option>
                                    {Options::BITRATES.into_iter().map(|rate| view! {
                                        <option value=rate.to_string()>{format!("{rate} kbps")}</option>
                                    }).collect_view()}
                                </select>
                            </Field>
                        </div>
                        <div class="ak-stack">
                            <Checkbox name="sort" label="Sort files" checked=true />
                            <Field label="Folder layout" hint="Use {artist}, {album}, {song}, or {track} for the track number." hint_id="doctor-layout-hint">
                                <input name="layout" class="ak-input" aria-describedby="doctor-layout-hint" type="text" spellcheck="false" maxlength="512" value=settings.layout required />
                            </Field>
                        </div>
                        <div class="doctor-options">
                            <Checkbox name="cover" label="Update missing or small covers" checked=true />
                            <Checkbox name="lyrics" label="Find missing lyrics" checked=true />
                            <Checkbox name="deduplicate" label="Quarantine identical songs" />
                        </div>
                        <div>
                            <Button kind=ButtonType::Submit>"Analyze library"</Button>
                        </div>
                    </fieldset>
                </form>
                <noscript><Notice tone=Tone::Info>"Library Doctor requires JavaScript to show progress and confirm changes."</Notice></noscript>
                <div data-doctor-error="" role="alert" hidden=true><Notice tone=Tone::Danger><span></span></Notice></div>
                <div data-doctor-job="" class="doctor-job ak-stack" hidden=true>
                    <h3 data-doctor-phase="" aria-live="polite"></h3>
                    <div data-doctor-progress="" hidden=true>
                        <ProgressBar value=0.0 label="Library Doctor progress" />
                        <p class="doctor-muted" data-doctor-progress-caption=""></p>
                    </div>
                    <dl class="doctor-summary" data-doctor-summary="" hidden=true>
                        <div><dt>"Songs to process"</dt><dd data-doctor-count="planned"></dd></div>
                        <div><dt>"Albums affected"</dt><dd data-doctor-count="planned_albums"></dd></div>
                        <div><dt>"Already optimized"</dt><dd data-doctor-count="optimized"></dd></div>
                    </dl>
                    <p class="doctor-muted" data-doctor-breakdown="" hidden=true></p>
                    <p class="doctor-muted" data-doctor-missing="" hidden=true></p>
                    <p class="doctor-muted" data-doctor-stale="" hidden=true>"Options changed. Analyze again to review the new plan."</p>
                    <p data-doctor-result="" role="status" hidden=true></p>
                    <div data-doctor-issues="" hidden=true>
                        <Notice tone=Tone::Warning>
                            <p data-doctor-issue-count=""></p>
                            <ul data-doctor-messages=""></ul>
                        </Notice>
                    </div>
                    <form data-doctor-confirm="" hidden=true>
                        <p class="doctor-muted">"Optimization uses the options saved with this analysis."</p>
                        <p data-doctor-quarantine="" hidden=true>"Duplicates will be moved to .audio-audit-doctor-duplicates in your music directory."</p>
                        <Button kind=ButtonType::Submit>"Optimize library"</Button>
                    </form>
                </div>
            </Section>
        </main>
    }).into_response())
}

pub(super) async fn overview(State(app): State<App>) -> Response {
    match Doctor::overview(app.music_root).await {
        Ok(totals) => ([(header::CACHE_CONTROL, "no-store")], Json(totals)).into_response(),
        Err(error) => {
            eprintln!("Read library overview: {error:#}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not read your music directory",
            )
                .into_response()
        }
    }
}

pub(super) async fn status(State(app): State<App>) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(app.doctor.status()),
    )
        .into_response()
}

pub(super) async fn analyze(
    State(app): State<App>,
    Json(configuration): Json<Configuration>,
) -> Response {
    let options = match Options::new(
        &configuration.format,
        &configuration.bitrate,
        configuration.layout,
        configuration.sort,
        configuration.cover,
        configuration.lyrics,
        configuration.deduplicate,
    ) {
        Ok(options) => options,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    match app.doctor.queue_analysis(options) {
        Ok(status) => {
            app.wake.notify_one();
            (StatusCode::ACCEPTED, Json(status)).into_response()
        }
        Err(error) => (StatusCode::CONFLICT, error.to_string()).into_response(),
    }
}

pub(super) async fn optimize(
    State(app): State<App>,
    Json(confirmation): Json<Confirmation>,
) -> Response {
    match app.doctor.queue_optimization(confirmation.id) {
        Ok(status) => {
            app.wake.notify_one();
            (StatusCode::ACCEPTED, Json(status)).into_response()
        }
        Err(error) => (StatusCode::CONFLICT, error.to_string()).into_response(),
    }
}
