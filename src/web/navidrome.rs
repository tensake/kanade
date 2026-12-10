use crate::navidrome::{AnnotationEdit, RemoteSong, Settings, SongAnnotations};

use super::*;

#[derive(Deserialize)]
pub(super) struct SettingsQuery {
    saved: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct NavidromeForm {
    #[serde(default)]
    url: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    path_prefix: String,
    report_playback: Option<String>,
    action: Option<String>,
}

pub(super) async fn page_view(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<SettingsQuery>,
) -> Response {
    render(&app, &headers, None, query.saved.as_deref(), None).await
}

async fn render(
    app: &App,
    headers: &HeaderMap,
    proposed: Option<Settings>,
    saved: Option<&str>,
    error: Option<String>,
) -> Response {
    let theme = theme(headers);
    let (stored, watches) =
        tokio::join!(app.store.navidrome_settings(), sidebar_watches(&app.store));
    let stored = match stored {
        Ok(settings) => settings,
        Err(error) => return internal_error(error, theme),
    };
    let configured = stored.is_some();
    let settings = proposed.or(stored);
    let url = settings
        .as_ref()
        .map_or_else(String::new, |s| s.url.clone());
    let username = settings
        .as_ref()
        .map_or_else(String::new, |s| s.username.clone());
    let prefix = settings
        .as_ref()
        .map_or_else(String::new, |s| s.path_prefix.clone());
    let playback = settings.as_ref().is_none_or(|s| s.report_playback);
    let saved = saved.map(|value| {
        if value == "removed" {
            "Navidrome disconnected."
        } else {
            "Connected to Navidrome."
        }
    });
    let status = if error.is_some() {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    let html = Owner::new().with(|| settings_page(theme, "navidrome", watches.as_deref(), view! {
        <Section title="Navidrome">
            <form class="ak-stack" method="post" action="/settings/navidrome" aria-label="Navidrome connection">
                {error.map(|message| view! { <Notice tone=Tone::Danger announce=true>{message}</Notice> })}
                {saved.map(|saved| view! {
                    <Notice tone=Tone::Success announce=true>{saved}</Notice>
                })}
                <p>"Songs shared by both libraries can display your Navidrome ratings and favourites."</p>
                <Field label="Server URL">
                    <input class="ak-input" name="url" type="url" required maxlength="1024" value=url
                        placeholder="https://music.example.com" />
                </Field>
                <Field label="Navidrome username">
                    <input class="ak-input" name="username" required maxlength="128" value=username
                        autocomplete="off" autocapitalize="none" spellcheck="false" />
                </Field>
                <Field label="Navidrome password" hint=if configured { "Leave blank to keep the saved password for this server." } else { "Use the password for your Navidrome account." }
                    hint_id="navidrome-password-hint">
                    <input class="ak-input" type="password" name="password" required=!configured maxlength="256"
                        autocomplete="new-password" aria-describedby="navidrome-password-hint" />
                </Field>
                <Field label="Navidrome path prefix" hint="Optional. Strip this prefix when Navidrome reports real paths with a different root."
                    hint_id="navidrome-path-hint">
                    <input class="ak-input" name="path_prefix" value=prefix maxlength="1024" placeholder="/music"
                        spellcheck="false" aria-describedby="navidrome-path-hint" />
                </Field>
                <Checkbox name="report_playback" label="Show kanade playback in Navidrome’s Now Playing" checked=playback />
                <Button kind=ButtonType::Submit icon=icon(SAVE)>"Test connection and save"</Button>
            </form>
            {configured.then(|| view! {
                <form class="account-logout" method="post" action="/settings/navidrome" aria-label="Disconnect Navidrome">
                    <input type="hidden" name="action" value="remove" />
                    <Button variant=ButtonVariant::Outline kind=ButtonType::Submit>"Disconnect Navidrome"</Button>
                </form>
            })}
        </Section>
    }));
    (status, html).into_response()
}

pub(super) async fn save(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<NavidromeForm>,
) -> Response {
    let theme = theme(&headers);
    if form.action.as_deref() == Some("remove") {
        return match app.navidrome.configure(&app.store, None).await {
            Ok(()) => Redirect::to("/settings/navidrome?saved=removed").into_response(),
            Err(error) => internal_error(error, theme),
        };
    }
    let mut settings = Settings {
        url: form.url,
        username: form.username,
        password: form.password,
        path_prefix: form.path_prefix,
        report_playback: form.report_playback.is_some(),
    };
    let stored = match app.store.navidrome_settings().await {
        Ok(settings) => settings,
        Err(error) => return internal_error(error, theme),
    };
    if settings.password.is_empty()
        && let Some(stored) = stored
        && settings.url.trim().trim_end_matches('/') == stored.url.trim_end_matches('/')
        && settings.username.trim() == stored.username
    {
        settings.password = stored.password;
    }
    let result = match settings.validate() {
        Ok(()) => app.navidrome.ping(&settings).await,
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        return render(
            &app,
            &headers,
            Some(settings),
            None,
            Some(error.to_string()),
        )
        .await;
    }
    match app.navidrome.configure(&app.store, Some(settings)).await {
        Ok(()) => Redirect::to("/settings/navidrome?saved=1").into_response(),
        Err(error) => internal_error(error, theme),
    }
}

pub(super) async fn page_catalog(app: &App, headers: &HeaderMap) -> Arc<crate::navidrome::Catalog> {
    // In-app requests can use the cache. A browser document load checks Navidrome again.
    let reload = headers
        .get("sec-fetch-mode")
        .is_none_or(|mode| mode == "navigate");
    app.navidrome.catalog(reload).await
}

pub(super) async fn annotations(State(app): State<App>, Path(token): Path<String>) -> Response {
    annotation_response(app.navidrome.song_annotations(&app.usage, &token).await)
}

pub(super) async fn edit_annotation(
    State(app): State<App>,
    Path(token): Path<String>,
    Json(edit): Json<AnnotationEdit>,
) -> Response {
    if matches!(edit, AnnotationEdit::Rating(rating) if rating > 5) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    annotation_response(
        app.navidrome
            .edit_annotation(&app.usage, &token, edit)
            .await,
    )
}

pub(super) async fn remote_annotations(State(app): State<App>, Path(id): Path<String>) -> Response {
    if id.is_empty() || id.len() > 256 {
        return StatusCode::NOT_FOUND.into_response();
    }
    annotation_response(app.navidrome.remote_song_annotations(&id).await)
}

pub(super) async fn edit_song(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(edit): Json<AnnotationEdit>,
) -> Response {
    if matches!(edit, AnnotationEdit::Rating(rating) if rating > 5) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    annotation_response(app.navidrome.edit_by_id(&id, edit).await)
}

fn annotation_response(result: anyhow::Result<Option<SongAnnotations>>) -> Response {
    match result {
        Ok(annotations) => Json(annotations).into_response(),
        Err(error) => {
            eprintln!("Navidrome song annotation: {error:#}");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

pub(super) fn song_annotations(url: Option<&str>, song: Option<&RemoteSong>) -> AnyView {
    let editor = annotation_controls(url, song, false);
    view! { <span class="song-annotations">{editor}</span> }.into_any()
}

pub(super) fn annotation_controls(
    url: Option<&str>,
    song: Option<&RemoteSong>,
    player: bool,
) -> AnyView {
    let annotations = song.map(RemoteSong::annotations).unwrap_or_default();
    let favourite = view! {
            <button class="song-favourite" type="button" data-annotation-favourite=""
                aria-label="Favourite" aria-pressed=annotations.favourite.to_string()
                data-filled=annotations.favourite.then_some("") title="Favourite">
                <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
                    <path d="M12 21s-8.1-4.9-9.7-10.1C.9 6.6 3.5 3.5 7 3.5c2 0 3.8 1 5 2.7 1.2-1.7 3-2.7 5-2.7 3.5 0 6.1 3.1 4.7 7.4C20.1 16.1 12 21 12 21Z" />
                </svg>
            </button>
    };
    let stars = view! {
            <span class="song-rating" role="group" aria-label="Star rating">
                {(1..=5).map(|rating| {
                    let label = if rating == 1 { "1 star".into() } else { format!("{rating} stars") };
                    view! {
                        <button type="button" data-annotation-star=rating.to_string()
                            aria-label=label.clone() title=label aria-pressed=(rating == annotations.rating).to_string()
                            data-filled=(rating <= annotations.rating).then_some("")>
                            <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
                                <path d="m12 2 3.1 6.3 6.9 1-5 4.9 1.2 6.9-6.2-3.3-6.2 3.3L7 14.2l-5-4.9 6.9-1L12 2Z" />
                            </svg>
                        </button>
                    }
                }).collect_view()}
            </span>
    };
    let buttons = if player {
        (favourite, stars).into_any()
    } else {
        (stars, favourite).into_any()
    };
    view! {
        <span class="song-annotation-controls" role="group" aria-label="Navidrome rating and favourite"
            data-annotation-controls="" data-annotation-url=url.map(str::to_owned)
            data-annotation-song=song.map(|song| song.id().to_owned())
            data-rating=annotations.rating.to_string() hidden=song.is_none()>{buttons}</span>
    }.into_any()
}
