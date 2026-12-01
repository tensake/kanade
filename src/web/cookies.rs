use axum::extract::Multipart;

use crate::cookies::normalize;

use super::*;

const EXPORT_GUIDE: &str =
    "https://github.com/yt-dlp/yt-dlp/wiki/Extractors#exporting-youtube-cookies";
const EXPORTERS: &str = "https://github.com/yt-dlp/yt-dlp/wiki/FAQ#how-do-i-pass-cookies-to-yt-dlp";

#[component]
pub(super) fn CookieSettings(
    imported: bool,
    feedback: Option<(Tone, &'static str)>,
) -> impl IntoView {
    view! {
        <Section title="YouTube cookies" flush=true class="download-cookies ak-stack">
            <p>"Audio Audit uses these cookies to retry audio downloads that require age verification."</p>
            <div><Badge tone=if imported { Tone::Success } else { Tone::Neutral }>
                {if imported { "Cookie file imported" } else { "No cookie file imported" }}
            </Badge></div>
            {feedback.map(|(tone, text)| view! { <Notice tone=tone announce=true>{text}</Notice> })}
            <details>
                <summary>"How to export YouTube Music cookies"</summary>
                <ol>
                    <li>"Open a private window and sign in to YouTube Music with your age-verified account."</li>
                    <li>"In that same tab, open "<Link href="https://www.youtube.com/robots.txt".to_owned()>"youtube.com/robots.txt"</Link>
                        ". Use a "<Link href=EXPORTERS.to_owned()>"cookie exporter listed by yt-dlp"</Link>
                        " with private-window access to export only youtube.com cookies in Netscape format."</li>
                    <li>"Close the private window, then import the file here. Keep the exported file private."</li>
                </ol>
                <Link href=EXPORT_GUIDE.to_owned()>"yt-dlp’s YouTube cookie export guide"</Link>
            </details>
            <form method="post" action="/settings/downloads/cookies" enctype="multipart/form-data"
                aria-label="Import YouTube cookies" class="ak-stack">
                <Field label="Cookies file" hint="Upload a Netscape cookies.txt file for youtube.com (up to 128 KiB)." hint_id="youtube-cookie-hint">
                    <input type="file" name="cookies" accept=".txt,text/plain" required
                        aria-describedby="youtube-cookie-hint" class="ak-input" />
                </Field>
                <div><Button kind=ButtonType::Submit icon=icon(SAVE)>
                    {if imported { "Replace cookies" } else { "Import cookies" }}
                </Button></div>
            </form>
            {imported.then(|| view! {
                <form method="post" action="/settings/downloads/cookies/remove" aria-label="Remove YouTube cookies">
                    <Button kind=ButtonType::Submit variant=ButtonVariant::Outline icon=icon(REMOVE)>"Remove cookies"</Button>
                </form>
            })}
        </Section>
    }
}

fn result(location: &'static str) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Redirect::to(location),
    )
        .into_response()
}

pub(super) async fn import(
    State(app): State<App>,
    headers: HeaderMap,
    mut upload: Multipart,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let invalid = || result("/settings/downloads?cookies=invalid");
    let field = match upload.next_field().await {
        Ok(Some(field)) if field.name() == Some("cookies") && field.file_name().is_some() => field,
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return error.status().into_response();
        }
        _ => return invalid(),
    };
    let bytes = match field.bytes().await {
        Ok(bytes) => bytes,
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return error.status().into_response();
        }
        Err(_) => return invalid(),
    };
    if !matches!(upload.next_field().await, Ok(None)) {
        return invalid();
    }
    let Some(contents) = normalize(&bytes) else {
        return invalid();
    };
    match app.cookies.save(contents).await {
        Ok(()) => result("/settings/downloads?cookies=imported"),
        Err(error) => internal_error(error, theme(&headers)),
    }
}

pub(super) async fn remove(State(app): State<App>, headers: HeaderMap) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match app.cookies.remove().await {
        Ok(()) => result("/settings/downloads?cookies=removed"),
        Err(error) => internal_error(error.into(), theme(&headers)),
    }
}
