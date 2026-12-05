use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Extension,
    extract::Request,
    http::{Method, Uri},
    middleware::Next,
};
use base64::{Engine, engine::general_purpose};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use super::*;
use crate::random;

const COOKIE: &str = "audio_audit_session";
const RECOVERY: &str = "RECOVERY_MODE_ADMIN_PASSWORD";

tokio::task_local! { static USERNAME: String; }

#[derive(Clone)]
pub(super) struct Session {
    username: String,
    token: Vec<u8>,
    recovery: bool,
}

#[derive(Clone)]
pub struct Auth {
    recovery: Option<[u8; 32]>,
    secure_cookie: bool,
    password_workers: Arc<Semaphore>,
}

impl Auth {
    pub fn new() -> Result<Self> {
        let recovery = match std::env::var(RECOVERY) {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => match dotenvy::from_path_iter(".env") {
                Ok(entries) => {
                    let mut value = None;
                    for entry in entries {
                        let (key, candidate) =
                            entry.map_err(|_| anyhow!("Invalid setting in .env"))?;
                        if key == RECOVERY {
                            value = Some(candidate);
                        }
                    }
                    value
                }
                Err(dotenvy::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                    None
                }
                Err(error) => return Err(error).context("Open .env"),
            },
            Err(error) => return Err(error).context("Read recovery password"),
        };
        Ok(Self {
            recovery: recovery
                .filter(|value| !value.is_empty())
                .map(|value| Sha256::digest(value).into()),
            secure_cookie: std::env::var("SESSION_COOKIE_SECURE")
                .is_ok_and(|value| value == "true" || value == "1"),
            password_workers: Arc::new(Semaphore::new(2)),
        })
    }

    async fn verify(
        &self,
        store: &Store,
        username: &str,
        password: String,
    ) -> Result<Option<Credential>> {
        if password.is_empty() || password.len() > 1024 || username.len() > 256 {
            return Ok(None);
        }
        let recovery = username == "admin"
            && self.recovery.is_some_and(|expected| {
                bool::from(expected.ct_eq(Sha256::digest(&password).as_slice()))
            });
        if let Some((name, hash)) = store.account().await?
            && name == username
        {
            let verify_hash = hash.clone();
            let valid = self
                .password_job(move || {
                    let parsed =
                        PasswordHash::new(&verify_hash).map_err(|error| anyhow!("{error}"))?;
                    Ok(Argon2::default()
                        .verify_password(password.as_bytes(), &parsed)
                        .is_ok())
                })
                .await?;
            if valid {
                return Ok(Some(Credential::Account(hash)));
            }
        }
        Ok(recovery.then_some(Credential::Recovery))
    }

    async fn password_job<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self.password_workers.clone().acquire_owned().await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            job()
        })
        .await?
    }

    fn cookie(&self, headers: &HeaderMap, value: &str, age: i64) -> HeaderValue {
        let secure = self.secure_cookie
            || headers
                .get("x-forwarded-proto")
                .is_some_and(|value| value == "https");
        HeaderValue::from_str(&format!(
            "{COOKIE}={value}; Path=/; Max-Age={age}; HttpOnly; SameSite=Lax{}",
            if secure { "; Secure" } else { "" }
        ))
        .expect("valid session cookie")
    }
}

enum Credential {
    Account(String),
    Recovery,
}

pub(super) fn username() -> Option<String> {
    USERNAME.try_with(Clone::clone).ok()
}

fn new_token() -> Result<(String, Vec<u8>)> {
    let bytes = random::<32>()?;
    Ok((
        general_purpose::URL_SAFE_NO_PAD.encode(bytes),
        Sha256::digest(bytes).to_vec(),
    ))
}

fn cookie_token(headers: &HeaderMap) -> Option<Vec<u8>> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(key, value)| {
            if key != COOKIE || value.len() != 43 {
                return None;
            }
            let token = general_purpose::URL_SAFE_NO_PAD.decode(value).ok()?;
            Some(Sha256::digest(token).to_vec())
        })
}

fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let (scheme, encoded) = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(general_purpose::STANDARD.decode(encoded).ok()?).ok()?;
    let (username, password) = decoded.split_once(':')?;
    Some((username.to_owned(), password.to_owned()))
}

async fn sign_in(
    app: &App,
    username: String,
    password: String,
) -> Result<Option<(Session, String)>> {
    let Some(credential) = app.auth.verify(&app.store, &username, password).await? else {
        tokio::time::sleep(Duration::from_millis(350)).await;
        return Ok(None);
    };
    let (value, token) = new_token()?;
    let (recovery, hash) = match credential {
        Credential::Account(hash) => (false, Some(hash)),
        Credential::Recovery => (true, None),
    };
    let created = app
        .store
        .open_session(token.clone(), username.clone(), hash)
        .await?;
    Ok(created.then_some((
        Session {
            username,
            token,
            recovery,
        },
        value,
    )))
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) async fn protect(State(app): State<App>, mut request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path == "/health" || path.starts_with("/assets/") {
        return next.run(request).await;
    }
    if !request.method().is_safe() && !local_mutation(request.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if path == "/login" {
        return no_store(next.run(request).await);
    }
    let stored = if let Some(token) = cookie_token(request.headers()) {
        match app.store.session(token.clone()).await {
            Ok(session) => session.map(|(username, recovery)| Session {
                username,
                token,
                recovery,
            }),
            Err(error) => return no_store(internal_error(error, theme(request.headers()))),
        }
    } else {
        None
    };
    let (session, cookie) = if let Some(session) = stored {
        (session, None)
    } else if let Some((username, password)) = basic_credentials(request.headers()) {
        match sign_in(&app, username, password).await {
            Ok(Some((session, value))) => {
                let cookie =
                    app.auth
                        .cookie(request.headers(), &value, crate::store::SESSION_SECONDS);
                (session, Some(cookie))
            }
            Ok(None) => return unauthorized(),
            Err(error) => return no_store(internal_error(error, theme(request.headers()))),
        }
    } else {
        if request.headers().contains_key(header::AUTHORIZATION) {
            return unauthorized();
        }
        let headers = request.headers();
        let wants_page = headers
            .get(header::ACCEPT)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|accept| accept.contains("text/html"));
        if wants_page && matches!(*request.method(), Method::GET | Method::HEAD) {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("next", &request.uri().to_string())
                .finish();
            return no_store(Redirect::to(&format!("/login?{query}")).into_response());
        }
        return unauthorized();
    };
    let username = session.username.clone();
    request.extensions_mut().insert(session);
    let mut response = USERNAME.scope(username, next.run(request)).await;
    if let Some(cookie) = cookie
        && !response.headers().contains_key(header::SET_COOKIE)
    {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    no_store(response)
}

fn local_mutation(headers: &HeaderMap) -> bool {
    if !same_site(headers) {
        return false;
    }
    if headers
        .get("sec-fetch-site")
        .is_some_and(|site| site == "same-origin")
    {
        return true;
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok());
    let authority = origin
        .to_str()
        .ok()
        .and_then(|origin| origin.parse::<Uri>().ok())
        .and_then(|origin| origin.authority().cloned());
    authority
        .zip(host)
        .is_some_and(|(origin, host)| origin.as_str().eq_ignore_ascii_case(host))
}

fn unauthorized() -> Response {
    no_store(
        (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                "Basic realm=\"Audio Audit\", charset=\"UTF-8\"",
            )],
        )
            .into_response(),
    )
}

#[derive(Deserialize)]
pub(super) struct LoginQuery {
    next: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct LoginForm {
    username: String,
    password: String,
    next: Option<String>,
}

fn destination(next: Option<String>) -> String {
    let Some(next) = next.filter(|value| {
        value.len() <= 2048
            && value.starts_with('/')
            && !value.starts_with("//")
            && !value.contains('\\')
    }) else {
        return "/".into();
    };
    match next.parse::<Uri>() {
        Ok(uri) if uri.path() != "/login" && uri.path() != "/logout" => next,
        _ => "/".into(),
    }
}

pub(super) async fn login_page(headers: HeaderMap, Query(query): Query<LoginQuery>) -> Response {
    login_view(&headers, destination(query.next), false)
}

fn login_view(headers: &HeaderMap, next: String, failed: bool) -> Response {
    let theme = theme(headers);
    Owner::new().with(|| {
        let document = view! {
            <html lang="en">
                <head>
                    <meta charset="utf-8" />
                    <meta name="viewport" content="width=device-width, initial-scale=1" />
                    <meta name="color-scheme" content=scheme(theme) />
                    <title>"Sign in | Librarian"</title>
                    <link rel="icon" href="/assets/librarian.svg" type="image/svg+xml" />
                    <link rel="stylesheet" href="/assets/aikyatchi.css" />
                    <link rel="stylesheet" href="/assets/audio-audit.css" />
                </head>
                <body>
                    <ThemeScope theme=theme class="sign-in">
                        <main>
                            <Section title="Sign in to Librarian">
                                <form method="post" action="/login" class="ak-stack">
                                    <input type="hidden" name="next" value=next />
                                    {failed.then(|| view! { <Notice tone=Tone::Danger announce=true>"Check your username and password."</Notice> })}
                                    <Field label="Username">
                                        <input class="ak-input" id="login-username" name="username" required
                                            maxlength="64" autocomplete="username" autocapitalize="none" spellcheck="false" autofocus />
                                    </Field>
                                    <Field label="Password">
                                        <input class="ak-input" id="login-password" type="password" name="password"
                                            required maxlength="256" autocomplete="current-password" />
                                    </Field>
                                    <Button kind=ButtonType::Submit>"Sign in"</Button>
                                </form>
                            </Section>
                        </main>
                    </ThemeScope>
                </body>
            </html>
        };
        let status = if failed { StatusCode::UNAUTHORIZED } else { StatusCode::OK };
        (status, Html(format!("<!doctype html>{}", document.to_html()))).into_response()
    })
}

pub(super) async fn login(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    let next = destination(form.next);
    match sign_in(&app, form.username.trim().to_owned(), form.password).await {
        Ok(Some((session, value))) => {
            let target = if session.recovery && matches!(app.store.account().await, Ok(None)) {
                "/settings/account"
            } else {
                &next
            };
            issue_cookie(&app, &headers, target, &value)
        }
        Ok(None) => login_view(&headers, next, true),
        Err(error) => internal_error(error, theme(&headers)),
    }
}

fn issue_cookie(app: &App, headers: &HeaderMap, target: &str, value: &str) -> Response {
    let mut response = Redirect::to(target).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        app.auth
            .cookie(headers, value, crate::store::SESSION_SECONDS),
    );
    response
}

pub(super) async fn logout(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = app.store.close_session(session.token).await {
        return internal_error(error, theme(&headers));
    }
    let mut response = Redirect::to("/login").into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, app.auth.cookie(&headers, "", 0));
    response
}

#[derive(Deserialize)]
pub(super) struct AccountQuery {
    saved: Option<String>,
}

pub(super) async fn account_page(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
    Query(query): Query<AccountQuery>,
) -> Response {
    account_view(&app, &headers, &session, query.saved.is_some(), None).await
}

async fn account_view(
    app: &App,
    headers: &HeaderMap,
    session: &Session,
    saved: bool,
    error: Option<&'static str>,
) -> Response {
    let theme = theme(headers);
    let (account, watches) = tokio::join!(app.store.account(), sidebar_watches(&app.store));
    let (username, setup) = match account {
        Ok(Some((username, _))) => (username, false),
        Ok(None) => (session.username.clone(), true),
        Err(error) => return internal_error(error, theme),
    };
    let recovery = session.recovery;
    let require_new = setup || recovery;
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    (status, Owner::new().with(|| settings_page(theme, "account", watches.as_deref(), view! {
        <Section flush=true title="Account">
            <form method="post" action="/settings/account" class="ak-stack" aria-label="Change account credentials">
                {saved.then(|| view! { <Notice tone=Tone::Success announce=true>"Account saved."</Notice> })}
                {error.map(|reason| view! { <Notice tone=Tone::Danger announce=true>{reason}</Notice> })}
                {setup.then(|| view! { <p>"Choose a username and password for future sign-ins."</p> })}
                <Field label="Username">
                    <input class="ak-input" id="account-username" name="username" value=username required maxlength="64"
                        autocomplete="username" autocapitalize="none" spellcheck="false" />
                </Field>
                <Field label=if recovery { "Recovery password" } else { "Current password" }>
                    <input class="ak-input" id="account-current" name="current_password" type="password"
                        required maxlength="256" autocomplete="current-password" />
                </Field>
                <Field label="New password"
                    hint=if require_new { "Use at least 12 characters." } else { "Use at least 12 characters. Leave blank to keep your password." } hint_id="account-password-hint">
                    <input class="ak-input" id="account-password" name="password" type="password"
                        required=require_new minlength="12" maxlength="256" autocomplete="new-password"
                        aria-describedby="account-password-hint" />
                </Field>
                <Field label="Confirm new password">
                    <input class="ak-input" id="account-confirm" name="confirmation" type="password"
                        required=require_new maxlength="256" autocomplete="new-password" />
                </Field>
                <Button kind=ButtonType::Submit icon=icon(SAVE)>"Save changes"</Button>
            </form>
            <form method="post" action="/logout" class="account-logout" data-native-submit="" aria-label="Sign out">
                <Button kind=ButtonType::Submit variant=ButtonVariant::Outline>"Sign out"</Button>
            </form>
        </Section>
    }))).into_response()
}

#[derive(Deserialize)]
pub(super) struct AccountForm {
    username: String,
    current_password: String,
    password: String,
    confirmation: String,
}

pub(super) async fn save_account(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
    Form(form): Form<AccountForm>,
) -> Response {
    let name = form.username.trim();
    let length = form.password.chars().count();
    let error = if name.is_empty()
        || name.chars().count() > 64
        || name.contains([':', '\n', '\r'])
        || name.chars().any(char::is_control)
    {
        Some("Use 1 to 64 characters for the username. Colons and control characters are invalid.")
    } else if ((!form.password.is_empty() || session.recovery) && length < 12) || length > 256 {
        Some("Use a password between 12 and 256 characters.")
    } else if form.password != form.confirmation {
        Some("The new passwords must match.")
    } else {
        None
    };
    if error.is_some() {
        return account_view(&app, &headers, &session, false, error).await;
    }
    let current_password = form.current_password;
    let verified = if session.recovery {
        app.auth.recovery.is_some_and(|expected| {
            current_password.len() <= 1024
                && bool::from(expected.ct_eq(Sha256::digest(&current_password).as_slice()))
        })
    } else {
        match app
            .auth
            .verify(&app.store, &session.username, current_password)
            .await
        {
            Ok(credential) => matches!(credential, Some(Credential::Account(_))),
            Err(error) => return internal_error(error, theme(&headers)),
        }
    };
    if !verified {
        tokio::time::sleep(Duration::from_millis(350)).await;
        return account_view(
            &app,
            &headers,
            &session,
            false,
            Some("Check your current password."),
        )
        .await;
    }
    let hash = if form.password.is_empty() {
        None
    } else {
        match app
            .auth
            .password_job(move || {
                let salt =
                    SaltString::encode_b64(&random::<16>()?).map_err(|error| anyhow!("{error}"))?;
                Argon2::default()
                    .hash_password(form.password.as_bytes(), &salt)
                    .map(|hash| hash.to_string())
                    .map_err(|error| anyhow!("{error}"))
            })
            .await
        {
            Ok(hash) => Some(hash),
            Err(error) => return internal_error(error, theme(&headers)),
        }
    };
    let (value, replacement) = match new_token() {
        Ok(token) => token,
        Err(error) => return internal_error(error, theme(&headers)),
    };
    match app
        .store
        .update_account(session.token, name.to_owned(), hash, replacement)
        .await
    {
        Ok(true) => issue_cookie(&app, &headers, "/settings/account?saved=1", &value),
        Ok(false) => Redirect::to("/login").into_response(),
        Err(error) => internal_error(error, theme(&headers)),
    }
}
