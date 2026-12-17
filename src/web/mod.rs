mod auth;
mod cookies;
mod direct;
mod discover;
mod doctor;
mod library;
mod match_picker;
mod navidrome;
mod player;
mod progress;
mod search;
mod sidebar;
mod usage;
mod watch;

use std::{path::PathBuf, sync::Arc};

use aikyatchi::{
    Badge, Button, ButtonType, ButtonVariant, Checkbox, EmptyState, Field, Link, NavItem, NavList,
    Notice, PickerItem, Section, SegmentedPicker, ThemeId, ThemeScope, ThemeSelector, Tone,
};
use axum::{
    Form, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use leptos::{children::ViewFn, prelude::*};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

pub use auth::Auth;

use self::sidebar::{NavPage, sidebar_watches};

use crate::{
    catalog::source::Source,
    cookies::{MAX_COOKIE_BYTES, YouTubeCookies},
    settings::{AudioFormat, DownloadSettings, SidecarSettings},
    store::{DEFAULT_INTERVAL_MINUTES, PAGE_SIZE, Store, Watch},
};

#[derive(Clone)]
pub struct App {
    pub providers: crate::recommendations::providers::Providers,
    pub rec_wake: Arc<Notify>,
    pub auth: Auth,
    pub navidrome: crate::navidrome::Navidrome,
    pub store: Store,
    pub wake: Arc<Notify>,
    pub music_root: PathBuf,
    pub doctor: crate::worker::doctor::Doctor,
    pub doctor_wake: Arc<Notify>,
    pub direct: crate::worker::direct::DirectDownloads,
    pub watch_activity: crate::worker::activity::WatchActivity,
    pub library: crate::worker::Library,
    pub cookies: YouTubeCookies,
    pub usage: crate::worker::usage::LibraryUsage,
    pub playback: crate::worker::playback::Playback,
}

#[derive(Deserialize)]
struct Paging {
    #[serde(default)]
    after: i64,
}

#[derive(Deserialize)]
struct WatchForm {
    url: String,
    #[serde(default)]
    label: String,
    enabled: Option<String>,
    new_only: Option<String>,
    interval: Option<String>,
    custom_interval: Option<String>,
    query: Option<String>,
    match_url: Option<String>,
    fallback: Option<String>,
    interval_unit: Option<String>,
    return_to: Option<String>,
}

const INTERVAL_PRESETS: [u32; 6] = [60, 180, 360, 720, 1440, 2880];

impl WatchForm {
    fn interval_minutes(&self) -> Result<Option<u32>, &'static str> {
        let Some(interval) = self.interval.as_deref() else {
            return Ok(None);
        };
        if interval == "custom" {
            let multiplier = match self.interval_unit.as_deref() {
                Some("minutes") => 1,
                Some("hours") => 60,
                _ => return Err("Choose minutes or hours for the custom interval."),
            };
            return self
                .custom_interval
                .as_deref()
                .and_then(|value| value.trim().parse::<u32>().ok())
                .and_then(|value| value.checked_mul(multiplier))
                .filter(|&minutes| minutes > 0)
                .map(Some)
                .ok_or(
                    "Enter a positive whole number of minutes or hours for the custom interval.",
                );
        }
        interval
            .parse::<u32>()
            .ok()
            .filter(|minutes| INTERVAL_PRESETS.contains(minutes))
            .map(Some)
            .ok_or("Choose a scan interval from the list.")
    }
}

#[derive(Deserialize)]
struct DownloadsForm {
    format: String,
    layout: String,
    cover: Option<String>,
    lyrics: Option<String>,
}

impl DownloadsForm {
    fn sidecars(&self) -> SidecarSettings {
        SidecarSettings {
            cover: self.cover.is_some(),
            lyrics: self.lyrics.is_some(),
        }
    }
}

#[derive(Deserialize)]
struct ThemeForm {
    theme: String,
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, content_type)], body)
}

pub fn router(state: App) -> Router {
    Router::new()
        .route("/", get(library::page_view))
        .route("/library/overview", get(library::overview))
        .route("/library/usage/history", get(usage::history))
        .route("/library/songs", get(player::songs))
        .route("/discover", get(discover::discover))
        .route("/discover/artwork", get(discover::collections::artwork))
        .route(
            "/discover/playlists/{key}",
            get(discover::collections::generated_playlist),
        )
        .route(
            "/discover/navidrome/{kind}/{id}",
            get(discover::collections::remote_collection),
        )
        .route(
            "/discover/deezer-albums/{id}",
            get(discover::collections::deezer_album),
        )
        .route(
            "/discover/albums/{key}/{generation}/{position}",
            get(discover::collections::resolve_album),
        )
        .route(
            "/discover/stream/{id}/listen",
            post(discover::collections::listened),
        )
        .route(
            "/discover/stream/{id}/annotations",
            get(navidrome::remote_annotations).post(navidrome::edit_song),
        )
        .route("/discover/stream/{id}", get(discover::collections::stream))
        .route(
            "/discover/albums/{id}",
            get(discover::preview::album).post(discover::preview::fetch_album),
        )
        .route("/discover/{key}/generate", post(discover::regenerate))
        .route(
            "/discover/{key}/{generation}/{position}",
            post(discover::feedback),
        )
        .route(
            "/discover/artists/{key}",
            get(discover::preview::artist).post(discover::preview::fetch_artist),
        )
        .route(
            "/settings/recommendations",
            get(discover::settings).post(discover::save),
        )
        .route("/library/audio/{token}/listen", post(discover::listened))
        .route("/search", get(search::results))
        .route("/library/audio/{token}", get(player::audio))
        .route("/library/audio/{token}/played", post(player::played))
        .route(
            "/library/audio/{token}/playback",
            post(player::report_playback),
        )
        .route(
            "/library/audio/{token}/annotations",
            get(navidrome::annotations).post(navidrome::edit_annotation),
        )
        .route(
            "/navidrome/songs/{id}/annotations",
            post(navidrome::edit_song),
        )
        .route("/library/artwork/{token}", get(player::artwork))
        .route("/doctor", get(doctor::page_view))
        .route("/direct-download", get(direct::page_view))
        .route("/direct-download/preview", post(direct::preview))
        .route("/direct-download/install", post(direct::install))
        .route("/direct-download/{id}/cancel", post(direct::cancel))
        .route("/activity", get(direct::activity))
        .route("/doctor/runs", get(doctor::runs))
        .route("/doctor/runs/{id}/stop", post(doctor::stop))
        .route("/library/doctor", get(doctor::status).post(doctor::analyze))
        .route("/library/doctor/duplicates", get(doctor::duplicates))
        .route(
            "/library/doctor/quarantine",
            get(doctor::quarantine_preview).post(doctor::delete_quarantine),
        )
        .route("/library/doctor/optimize", post(doctor::optimize))
        .route("/watches", get(dashboard))
        .route("/watches/sidebar", get(sidebar::watches_fragment))
        .route("/watch-status", get(watch_status))
        .route("/watches/{id}", get(watch::detail))
        .route("/watches/{id}/fetch", post(watch::fetch_preview))
        .route(
            "/watches/{id}/related",
            get(discover::preview::watch_artists),
        )
        .route("/watches/{id}/artist-metrics", get(watch::artist_metrics))
        .route("/watches/{id}/tracks", get(watch::statuses))
        .route("/watches/{id}/tracks/download", post(watch::download_all))
        .route(
            "/watches/{id}/tracks/{track}/download",
            post(watch::download),
        )
        .route("/login", get(auth::login_page).post(auth::login))
        .route("/logout", post(auth::logout))
        .route(
            "/settings/account",
            get(auth::account_page).post(auth::save_account),
        )
        .route(
            "/settings/navidrome",
            get(navidrome::page_view).post(navidrome::save),
        )
        .route("/settings", get(downloads))
        .route("/settings/downloads", get(downloads).post(save_downloads))
        .route("/settings/appearance", get(appearance))
        .route("/settings/theme", post(save_theme))
        .route(
            "/appearance",
            get(|| async { Redirect::to("/settings/appearance") }),
        )
        .route("/add", post(add_watch))
        .route("/edit/{id}", get(edit_page).post(edit_watch))
        .route("/watches/{id}/rescan", post(rescan_watch))
        .route("/remove/{id}", post(remove_watch))
        .route(
            "/assets/aikyatchi.css",
            get(|| async { asset("text/css; charset=utf-8", aikyatchi::STYLESHEET) }),
        )
        .route(
            "/assets/kanade.css",
            get(|| async { asset("text/css; charset=utf-8", include_str!("assets/kanade.css")) }),
        )
        .route(
            "/assets/aikyatchi.js",
            get(|| async { asset("text/javascript; charset=utf-8", aikyatchi::BROWSER_MODULE) }),
        )
        .route(
            "/assets/kanade.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("assets/kanade.js"),
                )
            }),
        )
        .route(
            "/assets/song-annotations.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("assets/song-annotations.js"),
                )
            }),
        )
        .route(
            "/assets/audio-player.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("assets/audio-player.js"),
                )
            }),
        )
        .route(
            "/assets/navigation.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("assets/navigation.js"),
                )
            }),
        )
        .route(
            "/assets/kanade.svg",
            get(|| async { asset("image/svg+xml", include_str!("assets/kanade.svg")) }),
        )
        .route("/health", get(|| async { StatusCode::NO_CONTENT }))
        .layer(DefaultBodyLimit::max(8 * 1024))
        .route(
            "/settings/recommendations/history",
            post(discover::import).layer(DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route(
            "/settings/downloads/cookies",
            post(cookies::import).layer(DefaultBodyLimit::max(MAX_COOKIE_BYTES + 8 * 1024)),
        )
        .route("/settings/downloads/cookies/remove", post(cookies::remove))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::protect,
        ))
        .with_state(state)
}

fn theme(headers: &HeaderMap) -> ThemeId {
    let cookies: Vec<_> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .collect();
    ["kanade_theme=", "release_watch_theme="]
        .into_iter()
        .find_map(|prefix| {
            cookies
                .iter()
                .find_map(|field| field.trim().strip_prefix(prefix)?.parse().ok())
        })
        .unwrap_or(ThemeId::System)
}

fn scheme(theme: ThemeId) -> &'static str {
    match theme.mode() {
        "Light" => "light",
        "Dark" => "dark",
        _ => "light dark",
    }
}

fn icon(path: &'static str) -> ViewFn {
    ViewFn::from(move || {
        view! {
            <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor"
                stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d=path />
            </svg>
        }
    })
}

const ADD: &str = "M12 5v14M5 12h14";
const EDIT: &str = "m14 6 4 4M5 19l4-.8L19 8a2.8 2.8 0 0 0-4-4L5.8 14.2 5 19Z";
const RESCAN: &str = "M20 11a8 8 0 1 0-2.3 6M20 4v7h-7";
const SAVE: &str = "m5 12 4 4L19 6";
const CLOSE: &str = "m6 6 12 12M18 6 6 18";
const REMOVE: &str = "M4 7h16M9 7V4h6v3M7 7l1 13h8l1-13M10 10v7m4-7v7";
const DOWNLOAD: &str = "M12 3v12m-4-4 4 4 4-4M5 16v4h14v-4";
const DOCTOR: &str = "M12 8v8m-4-4h8M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0Z";
const ACCOUNT: &str = "M20 21v-2a4 4 0 0 0-4-4H8a4 4 0 0 0-4 4v2M16 7a4 4 0 1 1-8 0 4 4 0 0 1 8 0Z";
const HEADPHONES: &str = "M3 14v-2a9 9 0 0 1 18 0v2M3 14h2a2 2 0 0 1 2 2v2a2 2 0 0 1-2 2H4a1 1 0 0 1-1-1Zm18 0h-2a2 2 0 0 0-2 2v2a2 2 0 0 0 2 2h1a1 1 0 0 0 1-1Z";
const RECOMMENDATIONS: &str =
    "M12 2l2.2 6.8L21 11l-6.8 2.2L12 20l-2.2-6.8L3 11l6.8-2.2L12 2ZM20 15v6m-3-3h6M4 3v4M2 5h4";
const PALETTE: &str = "M12 3a9 9 0 1 0 0 18h1.3a1.7 1.7 0 0 0 1-3.1 1.5 1.5 0 0 1 .9-2.7H18c2 0 3-1.7 3-4a9 9 0 0 0-9-8ZM7 12h.01M9 7.5h.01m5-.5h.01m3.5 4h.01";

fn page(
    theme: ThemeId,
    title: &'static str,
    current: NavPage,
    watches: Option<&[Watch]>,
    content: impl IntoView + 'static,
) -> Html<String> {
    page_with_search(theme, title, current, watches, "", content)
}

fn page_with_search(
    theme: ThemeId,
    title: &'static str,
    current: NavPage,
    watches: Option<&[Watch]>,
    query: &str,
    content: impl IntoView + 'static,
) -> Html<String> {
    let sidebar = sidebar::render(current, watches);
    let search = search::form(query.to_owned());
    let document = view! {
        <html lang="en">
            <head>
                <meta charset="utf-8" />
                <meta name="viewport" content="width=device-width, initial-scale=1" />
                <meta name="color-scheme" content=scheme(theme) />
                <title>{format!("{title} | kanade")}</title>
                <script inner_html=include_str!("assets/initial-layout.js")></script>
                <link rel="icon" href="/assets/kanade.svg" type="image/svg+xml" />
                <link rel="stylesheet" href="/assets/aikyatchi.css" />
                <link rel="stylesheet" href="/assets/kanade.css" />
                <script type="module" src="/assets/aikyatchi.js"></script>
                <script type="module" src="/assets/kanade.js"></script>
                <script type="module" src="/assets/audio-player.js"></script>
            </head>
            <body>
                <ThemeScope theme=theme class="app">
                    {sidebar}
                    {search}
                    <div data-app-view="">{content}</div>
                    <p class="app-navigation-status ak-visually-hidden" role="status" data-navigation-status=""></p>
                    <p class="app-navigation-status ak-visually-hidden" role="status" data-annotation-status=""></p>
                    <player::Player />
                </ThemeScope>
            </body>
        </html>
    };
    Html(format!("<!doctype html>{}", document.to_html()))
}

#[component]
fn WatchFields(
    url: String,
    label: String,
    hint_id: String,
    #[prop(optional)] autofocus: bool,
    #[prop(optional)] secondary: bool,
) -> impl IntoView {
    let label_text = if secondary {
        "Music link"
    } else {
        "YouTube Music link"
    };
    let hint = if secondary {
        "Paste a YouTube Music, Spotify, or SoundCloud artist or album link."
    } else {
        "Paste an artist handle, channel, or official album link."
    };
    view! {
        <Field label=label_text hint=hint hint_id=hint_id.clone()>
            <input class="ak-input" name="url" type="text" inputmode="url" spellcheck="false"
                autocomplete="off" autocapitalize="none" aria-describedby=hint_id
                placeholder="https://music.youtube.com/@artist" autofocus=autofocus required maxlength="2048" value=url />
        </Field>
        <Field label="Display name (optional)">
            <input class="ak-input" name="label" type="text" maxlength="120" placeholder="Name this watch" value=label />
        </Field>
    }
}

#[component]
fn WatchInterval(minutes: u32) -> impl IntoView {
    let custom = !INTERVAL_PRESETS.contains(&minutes);
    let in_hours = minutes.is_multiple_of(60);
    let custom_value = custom.then(|| (if in_hours { minutes / 60 } else { minutes }).to_string());
    let options = INTERVAL_PRESETS.into_iter().map(|value| view! {
        <option value=value.to_string() selected=value == minutes>{format!("{}h", value / 60)}</option>
    }).collect_view();
    view! {
        <div class="watch-interval-fields" data-watch-interval-fields="">
            <Field label="Check for updates">
                <select class="ak-input" name="interval" required>
                    {options}
                    <option value="custom" selected=custom>"Custom"</option>
                </select>
            </Field>
            <div class="watch-interval-custom" data-custom-interval="">
                <Field label="Custom interval">
                    <input class="ak-input" name="custom_interval" type="number" min="1"
                        max=u32::MAX.to_string() step="1" inputmode="numeric" value=custom_value />
                </Field>
                <Field label="Unit">
                    <select class="ak-input" name="interval_unit">
                        <option value="minutes" selected=!in_hours>"Minutes"</option>
                        <option value="hours" selected=in_hours>"Hours"</option>
                    </select>
                </Field>
            </div>
        </div>
    }
}

fn watch_interval(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("Every {minutes}m"),
        (hours, 0) => format!("Every {hours}h"),
        (hours, minutes) => format!("Every {hours}h {minutes}m"),
    }
}

fn watch_name(watch: &Watch) -> String {
    watch.display_name()
}

fn watch_kind(url: &str) -> &'static str {
    match Source::parse(url).ok().as_ref() {
        Some(Source::Artist(_) | Source::Handle(_)) => "Artist",
        Some(Source::Album(_) | Source::Playlist(_)) => "Album",
        None => match crate::catalog::secondary::Link::parse(url) {
            Some(link) if link.artist() => "Artist",
            Some(_) => "Album",
            None => "Watch",
        },
    }
}

fn watch_state(phase: &str) -> (&'static str, Tone, &'static str) {
    match phase {
        "running" => ("Scanning", Tone::Info, "info"),
        "complete" => ("Up to date", Tone::Success, "success"),
        "error" => ("Scan failed", Tone::Danger, "danger"),
        "paused" => ("Paused", Tone::Neutral, "neutral"),
        _ => ("Queued", Tone::Info, "info"),
    }
}

#[component]
fn EditFields(watch: Watch, in_dialog: bool, #[prop(optional)] detail: bool) -> impl IntoView {
    let id = watch.id;
    let form_id = format!("edit-fields-{id}");
    view! {
        <form id=form_id.clone() class="ak-stack" method="post" action=format!("/edit/{id}") aria-label="Edit watch">
            <input type="hidden" name="return_to" value=if detail { "detail" } else { "list" } />
            <WatchFields url=watch.url label=watch.label hint_id=format!("watch-link-{id}") autofocus=in_dialog secondary=true />
            <WatchInterval minutes=watch.interval_minutes />
            <Checkbox name="enabled" label="Enabled" checked=watch.enabled />
        </form>
        <div class="edit-scan">
            <p>{if watch.enabled { "Queue a scan using this watch’s saved settings." } else {
                "Refresh this catalog once while keeping the watch paused."
            }}</p>
            <form method="post" action=format!("/watches/{id}/rescan") aria-label="Rescan watch">
                <input type="hidden" name="return_to" value=if detail { "detail" } else { "list" } />
                <Button kind=ButtonType::Submit variant=ButtonVariant::Outline icon=icon(RESCAN)>"Rescan now"</Button>
            </form>
        </div>
        <div class="edit-actions">
            <form method="post" action=format!("/remove/{id}")>
                <Button kind=ButtonType::Submit variant=ButtonVariant::Danger icon=icon(REMOVE)>"Remove watch"</Button>
            </form>
            <div class="ak-cluster edit-submit">
                {if in_dialog {
                    view! { <form method="dialog">
                        <Button kind=ButtonType::Submit variant=ButtonVariant::Ghost icon=icon(CLOSE)>"Cancel"</Button>
                    </form> }.into_any()
                } else {
                    view! { <Link href=watch_destination(Some(id), detail.then_some("detail"))>"Cancel"</Link> }.into_any()
                }}
                <Button kind=ButtonType::Submit attr:form=form_id icon=icon(SAVE)>"Save changes"</Button>
            </div>
        </div>
    }
}

#[component]
fn EditTrigger(id: i64, name: String, #[prop(optional)] detail: bool) -> impl IntoView {
    view! {
        <form method="get" action=format!("/edit/{id}") data-edit-watch=format!("edit-watch-{id}")>
            {detail.then(|| view! { <input type="hidden" name="return_to" value="detail" /> })}
            <Button kind=ButtonType::Submit variant=ButtonVariant::Outline icon=icon(EDIT)
                class=if detail { "watch-edit-button" } else { "" }
                accessible_label=format!("Edit {name}")>"Edit"</Button>
        </form>
    }
}

#[component]
fn EditDialog(watch: Watch, #[prop(optional)] detail: bool) -> impl IntoView {
    let id = watch.id;
    let heading = format!("edit-heading-{id}");
    view! {
        <dialog class="edit-dialog" id=format!("edit-watch-{id}") aria-labelledby=heading.clone()>
            <h1 id=heading.clone()>"Edit watch"</h1>
            <EditFields watch=watch in_dialog=true detail=detail />
        </dialog>
    }
}

fn watch_counts(watch: &Watch) -> String {
    let (Some(songs), Some(albums)) = (watch.total_songs, watch.total_albums) else {
        return "Catalog totals pending".into();
    };
    let song_label = if songs == 1 { "song" } else { "songs" };
    let album_label = if albums == 1 { "album" } else { "albums" };
    format!("{songs} {song_label} · {albums} {album_label}")
}

#[component]
fn WatchCard(watch: Watch) -> impl IntoView {
    let id = watch.id;
    let name = watch_name(&watch);
    let name_for_edit = name.clone();
    let counts = watch_counts(&watch);
    let interval = watch_interval(watch.interval_minutes);
    let alias = (!watch.label.is_empty() && watch.label != name).then(|| watch.label.clone());
    let alias_hidden = alias.is_none();
    let (status, tone, _) = watch_state(&watch.phase);
    let is_error = watch.phase == "error";
    let error = if is_error {
        watch.status.clone()
    } else {
        String::new()
    };
    let kind = watch_kind(&watch.url);
    view! {
        <article class="watch-row" data-watch-id=id.to_string()>
            <div class="watch-description">
                <div class="watch-type">{kind}</div>
                <h3><Link href=format!("/watches/{id}") class="watch-title"><span data-watch-title="">{name}</span></Link></h3>
                <p class="watch-alias" data-watch-alias="" hidden=alias_hidden>{alias}</p>
                <p class="watch-counts">
                    <span data-watch-counts="">{counts}</span>
                    <span aria-hidden="true">" · "</span>
                    <span data-watch-interval="">{interval}</span>
                </p>
            </div>
            <div class="watch-status" data-watch-status="" aria-live="polite">
                <Badge tone=tone>{status}</Badge>
            </div>
            <EditTrigger id=id name=name_for_edit />
            <div class="watch-error" data-watch-error="" hidden=!is_error>
                <Notice tone=Tone::Danger>{error}</Notice>
            </div>
            <EditDialog watch=watch />
        </article>
    }
}

#[derive(Serialize)]
struct WatchStatus {
    id: i64,
    name: String,
    alias: String,
    counts: String,
    interval: String,
    status: &'static str,
    tone: &'static str,
    error: Option<String>,
}

async fn watch_status(State(app): State<App>, Query(paging): Query<Paging>) -> Response {
    match app.store.page(paging.after.max(0)).await {
        Ok(watches) => {
            let watches = watches
                .into_iter()
                .take(PAGE_SIZE as usize)
                .map(|watch| {
                    let (status, _, tone) = watch_state(&watch.phase);
                    let name = watch_name(&watch);
                    WatchStatus {
                        counts: watch_counts(&watch),
                        interval: watch_interval(watch.interval_minutes),
                        id: watch.id,
                        alias: if watch.label == name {
                            String::new()
                        } else {
                            watch.label
                        },
                        name,
                        status,
                        tone,
                        error: (watch.phase == "error").then_some(watch.status),
                    }
                })
                .collect::<Vec<_>>();
            ([(header::CACHE_CONTROL, "no-store")], Json(watches)).into_response()
        }
        Err(error) => {
            eprintln!("Watch status: {error:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn dashboard(
    State(app): State<App>,
    Query(paging): Query<Paging>,
    headers: HeaderMap,
) -> Response {
    watchlist(&app, theme(&headers), paging, None, None).await
}

async fn watchlist(
    app: &App,
    theme: ThemeId,
    paging: Paging,
    draft: Option<WatchForm>,
    result: Option<Result<crate::catalog::secondary::Matches, String>>,
) -> Response {
    let (watches, sidebar) = tokio::join!(
        app.store.page(paging.after.max(0)),
        sidebar_watches(&app.store)
    );
    let mut watches = match watches {
        Ok(watches) => watches,
        Err(error) => return internal_error(error, theme),
    };
    let has_more = watches.len() > PAGE_SIZE as usize;
    watches.truncate(PAGE_SIZE as usize);
    let next = if has_more {
        watches
            .last()
            .map(|watch| format!("/watches?after={}", watch.id))
    } else {
        None
    };

    Owner::new().with(|| {
        let entries = if watches.is_empty() {
            view! {
                <EmptyState title="No watches yet" description="Add an artist or album to get started." />
            }.into_any()
        } else {
            watches.into_iter().map(|watch| view! { <WatchCard watch=watch /> }).collect_view().into_any()
        };
        page(theme, "Watchlist", NavPage::Watchlist, sidebar.as_deref(), view! {
            <main class="app-main">
                <header class="page-heading"><h1>"Watchlist"</h1></header>
                <sidebar::TaskActivity scope="watcher" />
                {match (draft, result) {
                    (Some(watch), Some(Ok(matches))) => match_picker::picker(
                        matches, "/add", "Add watch",
                        move || view! {
                            <input type="hidden" name="url" value=watch.url.clone() />
                            <input type="hidden" name="label" value=watch.label.clone() />
                            <input type="hidden" name="interval" value=watch.interval.clone().unwrap_or_else(|| DEFAULT_INTERVAL_MINUTES.to_string()) />
                            {watch.custom_interval.as_ref().map(|value| view! { <input type="hidden" name="custom_interval" value=value.clone() /> })}
                            {watch.interval_unit.as_ref().map(|value| view! { <input type="hidden" name="interval_unit" value=value.clone() /> })}
                            {watch.new_only.is_some().then(|| view! { <input type="hidden" name="new_only" value="on" /> })}
                        },
                    ).into_any(),
                    (draft, result) => {
                        let (url, label, minutes, new_only) = draft.map_or_else(
                            || (String::new(), String::new(), DEFAULT_INTERVAL_MINUTES, false),
                            |watch| {
                                let minutes = watch.interval_minutes().ok().flatten().unwrap_or(DEFAULT_INTERVAL_MINUTES);
                                (watch.url, watch.label, minutes, watch.new_only.is_some())
                            },
                        );
                        view! {
                            <Section title="Add a watch" class="add-section">
                                {result.and_then(Result::err).map(|error| view! { <Notice tone=Tone::Danger>{error}</Notice> })}
                                <form method="post" action="/add" class="add-form" aria-label="Add a watch">
                                    <WatchFields url=url label=label hint_id="add-link-hint".to_owned() secondary=true />
                                    <WatchInterval minutes=minutes />
                                    <div class="add-options">
                                        <div class="new-only-option">
                                            <Checkbox name="new_only" label="Only download new songs" checked=new_only attr:aria-describedby="new-only-hint" />
                                            <p id="new-only-hint">"Start watching after recording the current songs."</p>
                                        </div>
                                        <Button kind=ButtonType::Submit icon=icon(ADD)>"Add watch"</Button>
                                    </div>
                                </form>
                            </Section>
                        }.into_any()
                    }
                }}
                <Section title="Your watches" flush=true class="watchlist">
                    <div class="watch-rows" data-watch-list=paging.after.max(0).to_string()>{entries}</div>
                    {(paging.after > 0 || next.is_some()).then(|| view! {
                        <nav class="ak-cluster watch-pagination" aria-label="Watchlist pages">
                            {(paging.after > 0).then(|| view! { <Link href="/watches".to_owned()>"First page"</Link> })}
                            {next.map(|url| view! { <Link href=url>"Next page"</Link> })}
                        </nav>
                    })}
                </Section>
            </main>
        }).into_response()
    })
}

#[derive(Deserialize)]
struct WatchReturn {
    return_to: Option<String>,
}

async fn edit_page(
    State(app): State<App>,
    Path(id): Path<i64>,
    Query(target): Query<WatchReturn>,
    headers: HeaderMap,
) -> Response {
    let detail = target.return_to.as_deref() == Some("detail");
    let theme = theme(&headers);
    let (watch, sidebar) = tokio::join!(app.store.watch(id), sidebar_watches(&app.store));
    match watch {
        Ok(Some(watch)) => Owner::new().with(|| page(theme, "Edit watch", NavPage::Watch(id), sidebar.as_deref(), view! {
            <main class="app-main">
                <header class="page-heading"><h1>"Edit watch"</h1></header>
                <Section flush=true class="edit-page"><EditFields watch=watch in_dialog=false detail=detail /></Section>
            </main>
        }).into_response()),
        Ok(None) => message(StatusCode::NOT_FOUND, theme, "This watch no longer exists."),
        Err(error) => internal_error(error, theme),
    }
}

fn settings_page(
    theme: ThemeId,
    current: &'static str,
    watches: Option<&[Watch]>,
    content: impl IntoView + 'static,
) -> Html<String> {
    let nav = vec![
        NavItem::new("downloads", "Downloads", "/settings/downloads")
            .with_icon(|| icon(DOWNLOAD).run()),
        NavItem::new("account", "Account", "/settings/account").with_icon(|| icon(ACCOUNT).run()),
        NavItem::new("navidrome", "Navidrome", "/settings/navidrome")
            .with_icon(|| icon(HEADPHONES).run()),
        NavItem::new(
            "recommendations",
            "Recommendations",
            "/settings/recommendations",
        )
        .with_icon(|| icon(RECOMMENDATIONS).run()),
        NavItem::new("appearance", "Appearance", "/settings/appearance")
            .with_icon(|| icon(PALETTE).run()),
    ];
    page(
        theme,
        "Settings",
        NavPage::Settings,
        watches,
        view! {
            <main class="app-main">
                <header class="page-heading"><h1>"Settings"</h1></header>
                <div class="settings-layout">
                    <NavList items=nav current=current.to_owned() label="Settings sections" class="settings-nav" />
                    {content}
                </div>
            </main>
        },
    )
}

async fn appearance(State(app): State<App>, headers: HeaderMap) -> Html<String> {
    let theme = theme(&headers);
    let watches = sidebar_watches(&app.store).await;
    let schemes = serde_json::to_string(
        &ThemeId::ALL
            .iter()
            .map(|id| (id.key(), scheme(*id)))
            .collect::<std::collections::BTreeMap<_, _>>(),
    )
    .expect("theme schemes are serializable");
    Owner::new().with(|| settings_page(theme, "appearance", watches.as_deref(), view! {
        <Section title="Appearance" flush=true class="settings-panel">
            <form method="post" action="/settings/theme" class="ak-stack" aria-label="Appearance"
                data-theme-form=schemes>
                <ThemeSelector selected=theme name="theme" />
                <p data-theme-error="" role="status" hidden=true>"Could not save the theme. Select it again to retry."</p>
                <noscript>
                    <Button kind=ButtonType::Submit icon=icon(SAVE)>"Apply theme"</Button>
                </noscript>
            </form>
        </Section>
    }))
}

fn download_page(
    theme: ThemeId,
    watches: Option<&[Watch]>,
    form: DownloadsForm,
    feedback: Option<(Tone, String)>,
    cookies_imported: bool,
    cookie_feedback: Option<(Tone, &'static str)>,
) -> Html<String> {
    let sidecars = form.sidecars();
    Owner::new().with(|| {
        let formats = AudioFormat::ALL.into_iter()
            .map(|format| PickerItem::new(format.extension(), format.label()))
            .collect();
        let selected = Signal::derive(move || form.format.clone());
        settings_page(theme, "downloads", watches, view! {
            <Section title="Downloads" flush=true class="settings-panel">
                <form method="post" action="/settings/downloads" class="ak-stack downloads-form" aria-label="Download settings">
                    {feedback.map(|(tone, text)| view! { <Notice tone=tone announce=true>{text}</Notice> })}
                    <SegmentedPicker name="format" label="Audio format" items=formats selected=selected
                        required=true show_label=true />
                    <p class="doctor-muted">"Original keeps the highest-quality audio stream available without re-encoding it."</p>
                    <Field label="Folder layout" hint="Relative to the music folder. Use {artist}, {album}, {track}, and {song}. The file extension is added automatically." hint_id="folder-layout-hint">
                        <input name="layout" class="ak-input" type="text" value=form.layout required maxlength="512"
                            list="folder-layout-examples" aria-describedby="folder-layout-hint" spellcheck="false" />
                    </Field>
                    <datalist id="folder-layout-examples">
                        <option value="{artist}/{album}/{song}" />
                        <option value="{artist}/{album}/{track} - {song}" />
                        <option value="{artist}/{song}" />
                        <option value="{album}/{song}" />
                    </datalist>
                    <fieldset class="format-field">
                        <legend>"Extra files"</legend>
                        <div class="ak-stack">
                            <Checkbox name="cover" label="Automatically download cover for songs" checked=sidecars.cover />
                            <Checkbox name="lyrics" label="Automatically download lyrics for songs" checked=sidecars.lyrics />
                        </div>
                    </fieldset>
                    <div class="ak-cluster">
                        <Button kind=ButtonType::Submit icon=icon(SAVE)>"Save download settings"</Button>
                    </div>
                </form>
                <cookies::CookieSettings imported=cookies_imported feedback=cookie_feedback />
            </Section>
        })
    })
}

#[derive(Deserialize)]
struct DownloadQuery {
    saved: Option<String>,
    cookies: Option<String>,
}

async fn downloads(
    State(app): State<App>,
    Query(query): Query<DownloadQuery>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    let cookies_imported = match app.cookies.imported().await {
        Ok(imported) => imported,
        Err(error) => return internal_error(error.into(), theme),
    };
    let cookie_feedback = match query.cookies.as_deref() {
        Some("imported") if cookies_imported => {
            Some((Tone::Success, "YouTube cookie file imported."))
        }
        Some("removed") if !cookies_imported => Some((Tone::Success, "YouTube cookies removed.")),
        Some("invalid") => Some((
            Tone::Danger,
            "Choose a Netscape cookies.txt export containing only YouTube cookies for youtube.com, up to 128 KiB.",
        )),
        _ => None,
    };
    match app.store.download_settings().await {
        Ok(settings) => {
            let feedback = (query.saved.as_deref() == Some("1"))
                .then(|| (Tone::Success, "Download settings saved.".into()));
            download_page(
                theme,
                sidebar_watches(&app.store).await.as_deref(),
                DownloadsForm {
                    format: settings.format.extension().into(),
                    layout: settings.layout,
                    cover: settings.sidecars.cover.then(|| "on".into()),
                    lyrics: settings.sidecars.lyrics.then(|| "on".into()),
                },
                feedback,
                cookies_imported,
                cookie_feedback,
            )
            .into_response()
        }
        Err(error) => internal_error(error, theme),
    }
}

async fn save_downloads(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<DownloadsForm>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let theme = theme(&headers);
    let mut settings = match DownloadSettings::new(&form.format, form.layout.clone()) {
        Ok(settings) => settings,
        Err(error) => {
            let imported = match app.cookies.imported().await {
                Ok(imported) => imported,
                Err(error) => return internal_error(error.into(), theme),
            };
            return (
                StatusCode::BAD_REQUEST,
                download_page(
                    theme,
                    sidebar_watches(&app.store).await.as_deref(),
                    form,
                    Some((Tone::Danger, error.to_string())),
                    imported,
                    None,
                ),
            )
                .into_response();
        }
    };
    settings.sidecars = form.sidecars();
    match app.store.save_download_settings(settings).await {
        Ok(()) => Redirect::to("/settings/downloads?saved=1").into_response(),
        Err(error) => internal_error(error, theme),
    }
}

fn same_site(headers: &HeaderMap) -> bool {
    !headers
        .get("sec-fetch-site")
        .is_some_and(|site| site == "cross-site" || site == "same-site")
}

async fn save_theme(headers: HeaderMap, Form(form): Form<ThemeForm>) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(selected) = form.theme.parse::<ThemeId>() else {
        return message(
            StatusCode::BAD_REQUEST,
            theme(&headers),
            "Choose a supported theme.",
        );
    };
    let cookie = format!(
        "kanade_theme={}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Lax",
        selected.key()
    );
    let mut response = if headers
        .get(header::ACCEPT)
        .is_some_and(|value| value == "application/json")
    {
        StatusCode::NO_CONTENT.into_response()
    } else {
        Redirect::to("/settings/appearance").into_response()
    };
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("valid theme cookie"),
    );
    response
}

async fn add_watch(
    State(app): State<App>,
    headers: HeaderMap,
    Form(mut watch): Form<WatchForm>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(link) = crate::catalog::secondary::Link::parse(&watch.url) {
        if watch.fallback.is_some() {
            let result = async {
                crate::catalog::Catalog::new()?
                    .secondary_watch_url(link)
                    .await
            }
            .await;
            match result {
                Ok(url) => watch.url = url,
                Err(error) => {
                    return message(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        theme(&headers),
                        error.to_string(),
                    );
                }
            }
            return save_watch(app, headers, None, watch, true).await;
        }
        match watch.match_url.take() {
            Some(url) if link.accepts_match(&url, true) => watch.url = url,
            Some(_) => {
                return message(
                    StatusCode::BAD_REQUEST,
                    theme(&headers),
                    "Select a YouTube Music artist or album.",
                );
            }
            None => {
                let result = match_picker::lookup(link, watch.query.as_deref(), true).await;
                return watchlist(
                    &app,
                    theme(&headers),
                    Paging { after: 0 },
                    Some(watch),
                    Some(result),
                )
                .await;
            }
        }
    }
    save_watch(app, headers, None, watch, true).await
}

async fn edit_watch(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(watch): Form<WatchForm>,
) -> Response {
    let enabled = watch.enabled.is_some();
    save_watch(app, headers, Some(id), watch, enabled).await
}

async fn save_watch(
    app: App,
    headers: HeaderMap,
    id: Option<i64>,
    watch: WatchForm,
    enabled: bool,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let theme = theme(&headers);
    let url = match Source::parse(&watch.url) {
        Ok(source) => source.url(),
        Err(error) => match crate::catalog::secondary::Link::parse(&watch.url)
            .and_then(|link| link.watch_url())
        {
            Some(url) => url,
            None => return message(StatusCode::BAD_REQUEST, theme, error),
        },
    };
    let label = watch.label.trim();
    if label.chars().count() > 120 {
        return message(
            StatusCode::BAD_REQUEST,
            theme,
            "Use a display name of 120 characters or fewer.",
        );
    }
    let interval = match watch.interval_minutes() {
        Ok(interval) => interval,
        Err(error) => return message(StatusCode::BAD_REQUEST, theme, error),
    };
    match app
        .store
        .save(
            id,
            label.to_owned(),
            url,
            enabled,
            watch.new_only.is_some(),
            interval,
        )
        .await
    {
        Ok(true) => {
            app.wake.notify_one();
            Redirect::to(&watch_destination(id, watch.return_to.as_deref())).into_response()
        }
        Ok(false) => message(StatusCode::NOT_FOUND, theme, "This watch no longer exists."),
        Err(error) => internal_error(error, theme),
    }
}

fn watch_destination(id: Option<i64>, target: Option<&str>) -> String {
    match id {
        Some(id) if target == Some("detail") => format!("/watches/{id}"),
        _ => "/watches".into(),
    }
}

async fn rescan_watch(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(target): Form<WatchReturn>,
) -> Response {
    let theme = theme(&headers);
    match app.store.rescan(id).await {
        Ok(true) => {
            app.wake.notify_one();
            Redirect::to(&watch_destination(Some(id), target.return_to.as_deref())).into_response()
        }
        Ok(false) => message(StatusCode::NOT_FOUND, theme, "This watch no longer exists."),
        Err(error) => internal_error(error, theme),
    }
}

async fn remove_watch(State(app): State<App>, Path(id): Path<i64>, headers: HeaderMap) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let theme = theme(&headers);
    match app.store.remove(id).await {
        Ok(true) => Redirect::to("/watches").into_response(),
        Ok(false) => message(StatusCode::NOT_FOUND, theme, "This watch no longer exists."),
        Err(error) => internal_error(error, theme),
    }
}

fn internal_error(error: anyhow::Error, theme: ThemeId) -> Response {
    eprintln!("Dashboard error: {error:#}");
    message(
        StatusCode::INTERNAL_SERVER_ERROR,
        theme,
        "There was a problem accessing the watchlist.",
    )
}

fn message(status: StatusCode, theme: ThemeId, reason: impl Into<String>) -> Response {
    let reason = reason.into();
    Owner::new().with(|| {
        (
            status,
            page(
                theme,
                "Request problem",
                NavPage::Watchlist,
                None,
                view! {
                    <main class="app-main">
                        <Section title="Request problem" flush=true>
                            <div class="ak-stack">
                                <Notice tone=Tone::Danger announce=true>{reason}</Notice>
                                <Link href="/watches".to_owned()>"Return to the watchlist"</Link>
                            </div>
                        </Section>
                    </main>
                },
            ),
        )
            .into_response()
    })
}
