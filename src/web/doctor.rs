use super::progress::TaskProgress;
use aikyatchi::{
    Badge, Button, ButtonType, ButtonVariant, Checkbox, EmptyState, Field, Link, Notice, Section,
    Tone,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use leptos::{children::ViewFn, prelude::*};
use serde::Deserialize;

use crate::{catalog::source::Source, settings::AudioFormat, worker::doctor::Options};

use super::{
    App, NavPage, REMOVE, SAVE, icon, internal_error, message, page, same_site, theme, watch_kind,
    watch_name,
};

#[component]
fn RunList() -> impl IntoView {
    view! {
        <div class="doctor-runs" data-doctor-runs="">
            <Section title="Doctor runs" flush=true>
                <div data-doctor-runs-empty="" hidden=true><EmptyState title="No active Doctor runs" /></div>
                <p class="doctor-muted" data-doctor-runs-message="" role="status" hidden=true></p>
                <ul class="doctor-run-list" data-doctor-run-list="" role="list"></ul>
                <template data-doctor-run-template="">
                    <li class="doctor-run-row">
                        <div class="doctor-run-detail">
                            <Link href="/doctor".to_owned() class="doctor-run-link">""</Link>
                            <div class="doctor-run-status">
                                <Badge tone=Tone::Info><span data-doctor-run-phase=""></span></Badge>
                                <span class="doctor-muted" data-doctor-run-count=""></span>
                            </div>
                        </div>
                        <Button variant=ButtonVariant::Ghost class="doctor-run-stop" accessible_label="Stop Doctor run"
                            icon=ViewFn::from(|| view! {
                                <span data-stop-icon="">{icon(REMOVE).run()}</span>
                                <span data-confirm-icon="">{icon(SAVE).run()}</span>
                            }) />
                    </li>
                </template>
            </Section>
        </div>
    }
}

#[derive(Deserialize)]
pub(super) struct Selection {
    scope: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Scope {
    watch: Option<i64>,
}

#[derive(Deserialize)]
pub(super) struct DuplicatePreview {
    id: u64,
    watch: Option<i64>,
}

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

pub(super) async fn page_view(
    State(app): State<App>,
    Query(selection): Query<Selection>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    let (mut watches, settings) =
        match tokio::try_join!(app.store.watches(), app.store.download_settings()) {
            Ok(result) => result,
            Err(error) => return internal_error(error, theme),
        };
    if let Some(id) = selection
        .scope
        .as_deref()
        .and_then(|scope| scope.parse::<i64>().ok())
        && !watches.iter().any(|watch| watch.id == id)
    {
        match app.store.watch(id).await {
            Ok(Some(watch)) if watch.preview => watches.push(watch),
            Ok(_) => {}
            Err(error) => return internal_error(error, theme),
        }
    }
    let current = app.doctor.status();
    let selected = match selection.scope.as_deref() {
        None => current.watch,
        Some("all") => None,
        Some(scope) => match scope.parse::<i64>() {
            Ok(id)
                if app.doctor.scoped_status(Some(id)).id != 0
                    || watches.iter().any(|watch| watch.id == id) =>
            {
                Some(id)
            }
            _ => return message(StatusCode::NOT_FOUND, theme, "This watch no longer exists."),
        },
    };
    let removed = selected.filter(|id| !watches.iter().any(|watch| watch.id == *id));
    let resume = (current.phase.is_open() && current.watch != selected).then(|| {
        let scope = current
            .watch
            .map_or_else(|| "all".to_owned(), |id| id.to_string());
        format!("/doctor?scope={scope}")
    });
    let resume_hidden = resume.is_none();
    let content = Owner::new().with(|| {
        let watch_options = watches.iter().map(|watch| {
            let name = watch_name(watch);
            let kind = watch_kind(Source::parse(&watch.url).ok().as_ref());
            let id = watch.id;
            view! { <option value=id.to_string() selected=selected == Some(id)>{format!("{name} ({kind})")}</option> }
        }).collect_view();
        let scope = view! {
            <form class="doctor-scope" method="get" action="/doctor" aria-label="Change Doctor scope">
                <Field label="Artist or album" hint="Switches the Doctor view immediately." hint_id="doctor-scope-hint">
                    <select class="ak-input" name="scope" aria-describedby="doctor-scope-hint" data-doctor-scope="">
                        <option value="all" selected=selected.is_none()>"All"</option>
                        {watch_options}
                        {removed.map(|id| view! { <option value=id.to_string() selected=selected == Some(id)>"Removed watch"</option> })}
                    </select>
                </Field>
            </form>
            <div hidden=resume_hidden data-doctor-resume="">
                <Link href=resume.unwrap_or_else(|| "/doctor".into()) class="doctor-resume">"View latest Doctor run"</Link>
            </div>
        };
        page(theme, "Doctor", NavPage::Doctor, Some(&watches), view! {
            <main class="app-main">
                <header class="page-heading"><h1>"Doctor"</h1></header>
                {panel(settings.layout, selected, removed.is_some() && selected == removed, scope)}
                <RunList />
            </main>
        })
    });
    ([(header::CACHE_CONTROL, "no-store")], content).into_response()
}

fn panel(
    layout: String,
    watch: Option<i64>,
    removed: bool,
    scope: impl IntoView + 'static,
) -> impl IntoView {
    let scoped = watch.is_some();
    view! {
        <div id="doctor-panel" data-library-doctor="" data-doctor-watch=watch.map(|id| id.to_string())>
            <Section class="doctor-surface doctor-controls" flush=true>
                {scope}
                <p class="doctor-intro">{if scoped {
                    "Sort, repair, or convert the downloaded songs on this watch. Review the analysis before applying changes."
                } else {
                    "Sort your music, repair covers and lyrics, and convert audio. Review the analysis before applying changes."
                }}</p>
                <form data-doctor-config="" class="ak-stack" aria-label="Doctor options" hidden=removed>
                    <fieldset class="doctor-fields" disabled=true>
                        <div class="doctor-formats">
                            <Field label="Output format">
                                <select name="format" class="ak-input">
                                    {AudioFormat::ALL.into_iter().map(|format| view! {
                                        <option value=format.extension()>{format.label()}</option>
                                    }).collect_view()}
                                    <option value="keep" selected=true>"Keep original format"</option>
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
                                <input name="layout" class="ak-input" aria-describedby="doctor-layout-hint" type="text" spellcheck="false" maxlength="512" value=layout required />
                            </Field>
                        </div>
                        <div class="doctor-options">
                            <Checkbox name="cover" label="Update missing or small covers" checked=true />
                            <Checkbox name="lyrics" label="Find missing lyrics" checked=true />
                            <Checkbox name="deduplicate" label="Quarantine identical songs" />
                        </div>
                        <div>
                            <Button kind=ButtonType::Submit>{if scoped { "Analyze downloaded songs" } else { "Analyze library" }}</Button>
                        </div>
                    </fieldset>
                </form>
                <noscript><Notice tone=Tone::Info>"Library Doctor requires JavaScript to show progress and confirm changes."</Notice></noscript>
                <div data-doctor-error="" role="alert" hidden=true><Notice tone=Tone::Danger><span></span></Notice></div>
            </Section>
            <Section class="doctor-surface doctor-job ak-stack" flush=true
                attr:data-doctor-job="" attr:hidden=true attr:aria-labelledby="doctor-phase">
                <h2 id="doctor-phase" data-doctor-phase="" aria-live="polite"></h2>
                <div data-doctor-progress="" hidden=true>
                    <TaskProgress />
                    <p class="doctor-muted" data-doctor-progress-caption=""></p>
                </div>
                <dl class="doctor-summary" data-doctor-summary="" hidden=true>
                    <div><dt>"Songs to process"</dt><dd data-doctor-count="planned"></dd></div>
                    <div><dt>"Albums affected"</dt><dd data-doctor-count="planned_albums"></dd></div>
                    <div><dt>"Already optimized"</dt><dd data-doctor-count="optimized"></dd></div>
                </dl>
                <p class="doctor-muted" data-doctor-breakdown="" hidden=true></p>
                <p class="doctor-muted" data-doctor-missing="" hidden=true></p>
                <p class="doctor-muted" data-doctor-deferred="" hidden=true></p>
                <p class="doctor-muted" data-doctor-stale="" hidden=true>"Options changed. Analyze again to review the new plan."</p>
                <p data-doctor-result="" role="status" hidden=true></p>
                <div data-doctor-cleanup="" hidden=true>
                    <Button variant=ButtonVariant::Outline class="doctor-cleanup-open" icon=icon(REMOVE)>
                        "Delete quarantined songs"
                    </Button>
                </div>
                <p data-doctor-deleted="" tabindex="-1" role="status" hidden=true></p>
                <dialog class="doctor-cleanup-dialog" data-doctor-cleanup-dialog="" aria-labelledby="doctor-cleanup-heading">
                    <form data-doctor-cleanup-form="" class="ak-stack" method="dialog">
                        <h2 id="doctor-cleanup-heading">"Delete quarantined songs"</h2>
                        <p>"Review the files to permanently delete and the library copy Doctor kept for each song."</p>
                        <p data-doctor-cleanup-status="" role="status"></p>
                        <ul class="doctor-cleanup-list" data-doctor-cleanup-list="" aria-label="Quarantined songs" tabindex="0" hidden=true></ul>
                        <div class="ak-cluster">
                            <Button variant=ButtonVariant::Outline class="doctor-cleanup-close">"Cancel"</Button>
                            <Button kind=ButtonType::Submit class="doctor-cleanup-delete" disabled=true>"Permanently delete"</Button>
                        </div>
                    </form>
                </dialog>
                <div data-doctor-issues="" hidden=true>
                    <Notice tone=Tone::Warning>
                        <p data-doctor-issue-count=""></p>
                        <ul data-doctor-messages=""></ul>
                    </Notice>
                </div>
                <form data-doctor-confirm="" class="doctor-confirm" aria-label="Confirm optimization" hidden=true>
                    <p class="doctor-muted">"Optimization uses the options saved with this analysis."</p>
                    <div data-doctor-quarantine="" class="doctor-quarantine" hidden=true>
                        <h3 id="doctor-duplicates-heading">"Files to quarantine"</h3>
                        <p class="doctor-muted">"Doctor moves these duplicates to .kanade-doctor-duplicates in your music directory."</p>
                        <p data-doctor-duplicate-status="" role="status" hidden=true></p>
                        <div class="doctor-duplicate-scroll" data-doctor-duplicate-scroll="" role="region"
                            tabindex="0" aria-labelledby="doctor-duplicates-heading" hidden=true>
                            <ul data-doctor-duplicates=""></ul>
                        </div>
                    </div>
                    <Button kind=ButtonType::Submit class="doctor-optimize">{if scoped { "Optimize downloaded songs" } else { "Optimize library" }}</Button>
                </form>
            </Section>
        </div>
    }
}

pub(super) async fn status(State(app): State<App>, Query(scope): Query<Scope>) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(app.doctor.scoped_status(scope.watch)),
    )
        .into_response()
}

pub(super) async fn runs(State(app): State<App>) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(app.doctor.open_runs()),
    )
        .into_response()
}

pub(super) async fn stop(
    State(app): State<App>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> StatusCode {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN;
    }
    if app.doctor.stop(id) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

pub(super) async fn duplicates(
    State(app): State<App>,
    Query(preview): Query<DuplicatePreview>,
) -> Response {
    match app
        .doctor
        .duplicate_paths(preview.watch, preview.id, &app.music_root)
    {
        Some(paths) => ([(header::CACHE_CONTROL, "no-store")], Json(paths)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn quarantine_preview(
    State(app): State<App>,
    Query(preview): Query<DuplicatePreview>,
) -> Response {
    match app
        .doctor
        .quarantine_preview(preview.watch, preview.id, &app.music_root)
    {
        Some(songs) => ([(header::CACHE_CONTROL, "no-store")], Json(songs)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn delete_quarantine(
    State(app): State<App>,
    Query(scope): Query<Scope>,
    headers: HeaderMap,
    Json(confirmation): Json<Confirmation>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match tokio::task::spawn_blocking(move || {
        app.doctor
            .delete_quarantine(scope.watch, confirmation.id, &app.music_root)
    })
    .await
    {
        Ok(Ok(status)) => ([(header::CACHE_CONTROL, "no-store")], Json(status)).into_response(),
        Ok(Err(error)) => (StatusCode::CONFLICT, error.to_string()).into_response(),
        Err(error) => internal_error(error.into(), theme(&headers)),
    }
}

pub(super) async fn analyze(
    State(app): State<App>,
    Query(scope): Query<Scope>,
    headers: HeaderMap,
    Json(configuration): Json<Configuration>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let name = if let Some(id) = scope.watch {
        match app.store.watch(id).await {
            Ok(Some(watch)) => watch_name(&watch),
            Ok(None) => {
                return (StatusCode::NOT_FOUND, "This watch no longer exists.").into_response();
            }
            Err(error) => return internal_error(error, theme(&headers)),
        }
    } else {
        "Full library".into()
    };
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
    match app.doctor.queue_analysis(options, scope.watch, name) {
        Ok(status) => {
            app.doctor_wake.notify_one();
            (StatusCode::ACCEPTED, Json(status)).into_response()
        }
        Err(error) => (StatusCode::CONFLICT, error.to_string()).into_response(),
    }
}

pub(super) async fn optimize(
    State(app): State<App>,
    Query(scope): Query<Scope>,
    headers: HeaderMap,
    Json(confirmation): Json<Confirmation>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match app.doctor.queue_optimization(confirmation.id, scope.watch) {
        Ok(status) => {
            app.doctor_wake.notify_one();
            (StatusCode::ACCEPTED, Json(status)).into_response()
        }
        Err(error) => (StatusCode::CONFLICT, error.to_string()).into_response(),
    }
}
