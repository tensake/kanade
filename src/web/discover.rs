use super::*;
use crate::recommendations::{self as rec, model::*};

pub(super) mod collections;
pub(super) mod preview;
use crate::store::recommendations::Job;
use anyhow::{Context, Result, ensure};
use collections::{collection_url, playlist_url, track_art};
use std::collections::HashMap;

async fn scope(app: &App) -> String {
    rec::owner(app.navidrome.recommendation_account().await.as_deref())
}
fn date(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%d %b %Y, %H:%M %Z")
                .to_string()
        })
        .unwrap_or_default()
}
#[derive(Deserialize)]
pub(super) struct DiscoverQuery {
    notice: Option<String>,
}
pub(super) async fn discover(State(app): State<App>, headers: HeaderMap) -> Response {
    let t = theme(&headers);
    let watches = sidebar_watches(&app.store).await;
    let account = app.navidrome.recommendation_account().await;
    let owner = rec::owner(account.as_deref());
    let result: Result<_> = async {
        let config = app.store.rec_config(owner.clone()).await?;
        let mut playlists = Vec::new();
        let mut managed = std::collections::HashSet::new();
        for kind in KINDS {
            let job = app.store.rec_job(owner.clone(), kind).await?;
            managed.extend(job.remote.clone());
            if playlist_tracks(&job, &config).next().is_some() {
                playlists.push((kind, job));
            }
        }
        Ok((playlists, managed, config))
    }
    .await;
    let (playlists, managed, config) = match result {
        Ok(value) => value,
        Err(error) => return internal_error(error, t),
    };
    let personal = match account {
        Some(account) => app
            .navidrome
            .collections(&account)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|(id, _)| !managed.contains(id))
            .collect::<Vec<_>>(),
        None => Vec::new(),
    };
    Owner::new().with(|| {
        let (external, rediscover): (Vec<_>, Vec<_>) =
            playlists.into_iter().partition(|(kind, _)| kind.external());
        let cards = |entries: Vec<(Kind, Job)>| entries.into_iter()
            .map(|(kind, job)| playlist_card(kind, job, &config)).collect_view();
        page(t, "Discover", NavPage::Discover, watches.as_deref(), view! {
            <main class="app-main discover">
                <header class="page-heading discover-page-heading">
                    <h1>"Discover"</h1>
                    <a class="ak-button discover-settings-link" href="/settings/recommendations"
                        aria-label="Recommendation settings" title="Recommendation settings">{icon(sidebar::SETTINGS).run()}</a>
                </header>
                {cards(external)}
                {(!rediscover.is_empty()).then(|| view! {
                    <section class="rediscover"><h2>"Rediscover"</h2>{cards(rediscover)}</section>
                })}
                {(!personal.is_empty()).then(|| view! {
                    <Section title="Your playlists">
                        <ul class="discover-collections">
                            {personal.into_iter().map(|(id, name)| view! {
                                <li><a href=collection_url("playlist", &id)>{name}</a></li>
                            }).collect_view()}
                        </ul>
                    </Section>
                })}
            </main>
        }).into_response()
    })
}

fn playlist_tracks<'a>(
    job: &'a Job,
    config: &'a Config,
) -> impl Iterator<Item = (usize, &'a Song)> {
    job.playlist
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, song)| !config.artist_blacklisted(&song.artist))
}

fn playlist_card(kind: Kind, job: Job, config: &Config) -> impl IntoView + use<> {
    let count = playlist_tracks(&job, config).count();
    let cover = playlist_tracks(&job, config).find_map(|(_, song)| track_art(song));
    let refresh = (!config.disabled.contains(kind.key()) && job.due > 0)
        .then(|| chrono::DateTime::from_timestamp(job.due, 0))
        .flatten()
        .map(|time| (time.to_rfc3339(), date(job.due)));
    let updated = (job.updated > 0).then(|| format!("Updated {}", date(job.updated)));
    view! {
        <article class="discover-playlist">
            <a class="discover-heading discover-collection-link" href=playlist_url(kind)>
                <span class="track-thumbnail">
                    {cover.map(|url| view! {<img data-song-artwork="" src=url alt="" width="80" height="80" loading="lazy" referrerpolicy="no-referrer" />})}
                </span>
                <div>
                    <h3>{kind.name()}</h3><p>{kind.description()}</p>
                    <small>{format!("{count} tracks")}
                        {refresh.map(|(iso, date)| view! { " · "<time datetime=iso data-rec-refresh="">{format!("Next refresh {date}")}</time> })}
                        {updated.map(|value| format!(" · {value}"))}
                    </small>
                </div>
            </a>
        </article>
    }
}

pub(super) async fn regenerate(
    State(app): State<App>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(k) = Kind::parse(&key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(e) = app.store.rec_request(scope(&app).await, k).await {
        return internal_error(e, theme(&headers));
    }
    app.rec_wake.notify_one();
    Redirect::to("/settings/recommendations").into_response()
}
#[derive(Deserialize)]
pub(super) struct Action {
    action: String,
}
pub(super) async fn feedback(
    State(app): State<App>,
    headers: HeaderMap,
    Path((key, id, i)): Path<(String, i64, usize)>,
    Form(f): Form<Action>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(k) = Kind::parse(&key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let account = app.navidrome.recommendation_account().await;
    let owner = rec::owner(account.as_deref());
    let notice = if f.action == "acquire" {
        "acquire"
    } else {
        "feedback"
    };
    let success = format!("{}?notice={notice}", playlist_url(k));
    let result: Result<bool> = async {
        let j = app.store.rec_job(owner.clone(), k).await?;
        let Some(s) = j.playlist.tracks.get(i).filter(|_| id == j.generation) else {
            return Ok(false);
        };
        match f.action.as_str() {
            "acquire" if k.external() && !s.owned() => {
                app.store.rec_acquire(owner, id, i).await?;
                app.rec_wake.notify_one();
                Ok(true)
            }
            "favourite" if !s.remote.is_empty() => {
                let a = account.as_ref().context("Navidrome account changed")?;
                app.navidrome.favourite_recommendation(a, &s.remote).await?;
                app.store.rec_feedback(owner, id, i, f.action).await
            }
            "song" | "artist" | "more" => app.store.rec_feedback(owner, id, i, f.action).await,
            _ => Ok(false),
        }
    }
    .await;
    match result {
        Ok(true) => Redirect::to(&success).into_response(),
        Ok(false) => StatusCode::CONFLICT.into_response(),
        Err(e) => internal_error(e, theme(&headers)),
    }
}
fn number(key: &'static str, label: &'static str, value: i64, min: i64, max: i64) -> impl IntoView {
    view! {<label>{label}<input class="ak-input" type="number" name=key value=value min=min max=max required/></label>}
}
fn check(key: &str, label: &str, on: bool) -> impl IntoView + use<> {
    view! {<label><input type="checkbox" name=key.to_owned() checked=on/>" "{label.to_owned()}</label>}
}
pub(super) async fn settings(State(app): State<App>, headers: HeaderMap) -> Response {
    let owner = scope(&app).await;
    let result: Result<_> = async {
        let config = app.store.rec_config(owner.clone()).await?;
        let mut jobs = Vec::new();
        for kind in KINDS {
            jobs.push((kind, app.store.rec_job(owner.clone(), kind).await?));
        }
        Ok((config, jobs))
    }
    .await;
    let (c, jobs) = match result {
        Ok(value) => value,
        Err(error) => return internal_error(error, theme(&headers)),
    };
    let watches = sidebar_watches(&app.store).await;
    Owner::new().with(||settings_page(theme(&headers),"recommendations",watches.as_deref(),view!{<Section title="Recommendations" class="settings-panel"><form class="ak-stack discover-settings" action="/settings/recommendations" method="post"><fieldset><legend>"Providers"</legend>{check("deezer","Deezer",c.deezer)}{check("youtube","YouTube Music",c.youtube)}{check("listenbrainz","ListenBrainz",c.listenbrainz)}{check("musicbrainz","MusicBrainz metadata",c.musicbrainz)}<label>"ListenBrainz username"<input class="ak-input" name="username" maxlength="64" value=c.username/></label></fieldset>
 <fieldset><legend>"Playlists"</legend>{jobs.into_iter().map(|(kind, job)| {
     let busy = matches!(job.status.as_str(), "Generating" | "Queued" | "Preparing downloads");
     view! {<div class="playlist-setting" data-rec-pending=busy.then_some("")>
         {check(kind.key(), kind.name(), !c.disabled.contains(kind.key()))}
         <label>"Tracks"<input class="ak-input" type="number" required name=format!("size_{}",kind.key()) min="1" max="100" value=c.sizes[kind.key()]/></label>
         <button class="ak-button" type="submit" form=format!("regenerate-{}",kind.key())
             disabled=busy aria-label=format!("Regenerate {}",kind.name())>"Regenerate"</button>
         {(!job.status.is_empty()).then(||view!{<small role="status">{job.status}</small>})}
     </div>}
 }).collect_view()}</fieldset>
 <fieldset><legend>"Schedule"</legend>{number("days","Refresh interval in days (7 runs on Mondays)",c.days,1,90)}{number("hour","Hour in server timezone",c.hour,0,23)}{check("acquire","Download missing recommendations as temporary tracks",c.acquire)}</fieldset>
 <fieldset><legend>"Navidrome ratings"</legend>{number("discard_rating","Discard temporary tracks rated at or below",c.discard_rating.into(),0,4)}{number("keep_rating","Keep temporary tracks rated at or above",c.keep_rating.into(),1,5)}<p>"Favourites are always kept. Unrated tracks stay temporary."</p></fieldset>
 <fieldset><legend>"Artist blacklist"</legend><label for="artist-blacklist">"Artists to block, one per line"<textarea id="artist-blacklist" class="ak-input" name="artist_blacklist" rows="4" maxlength="8192">{c.artist_blacklist.iter().filter(|name| norm(name) != norm(PERMANENTLY_BLOCKED_ARTIST)).cloned().collect::<Vec<_>>().join("\n")}</textarea></label></fieldset>
 <details><summary>"Ranking and eligibility"</summary><fieldset><legend>"Track selection"</legend>{number("cooldown","Discovery cooldown in days",c.cooldown,0,365)}{number("diversity","Maximum tracks per artist",c.diversity as i64,1,100)}{number("forgotten_days","Forgotten Favourites minimum days since play",c.forgotten_days,1,3650)}{number("forgotten_plays","Forgotten Favourites minimum plays",c.forgotten_plays.into(),1,1000)}{number("library_days","Overlooked tracks minimum days since play",c.library_days,1,3650)}{number("library_plays","Overlooked tracks maximum plays",c.library_plays.into(),0,100)}{number("obscurity","Hidden Gems obscurity weight (%)",c.obscurity.into(),0,100)}</fieldset></details><button class="ak-button">"Save recommendation settings"</button></form>
 {KINDS.into_iter().map(|kind| view! {<form hidden id=format!("regenerate-{}",kind.key())
     method="post" action=format!("/discover/{}/generate",kind.key())></form>}).collect_view()}
 <details><summary>"Import historical listens"</summary><form method="post" action="/settings/recommendations/history" enctype="multipart/form-data" class="ak-stack"><label>"Listening months from your ListenBrainz export (.jsonl)"<input type="file" name="months" accept=".jsonl" multiple required/></label><p>"Select files from the listens folder of your extracted export. Importing a month again skips existing events."</p><button class="ak-button">"Import listening history"</button></form></details></Section>})).into_response()
}
fn config(f: HashMap<String, String>) -> Result<Config> {
    let mut c = Config::default();
    let n = |k: &str, min: i64, max: i64| -> Result<i64> {
        let v: i64 = f.get(k).context("Missing number")?.parse()?;
        ensure!((min..=max).contains(&v), "Number outside allowed range");
        Ok(v)
    };
    c.deezer = f.contains_key("deezer");
    c.youtube = f.contains_key("youtube");
    c.musicbrainz = f.contains_key("musicbrainz");
    c.listenbrainz = f.contains_key("listenbrainz");
    c.acquire = f.contains_key("acquire");
    if let Some(artists) = f.get("artist_blacklist") {
        ensure!(artists.len() <= 32768, "Artist blacklist is too long");
        c.artist_blacklist = artists
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty() && norm(name) != norm(PERMANENTLY_BLOCKED_ARTIST))
            .map(str::to_owned)
            .collect();
    }
    c.username = f
        .get("username")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    ensure!(
        c.username.len() <= 64 && !c.username.chars().any(char::is_control),
        "Invalid ListenBrainz username"
    );
    for k in KINDS {
        if !f.contains_key(k.key()) {
            c.disabled.insert(k.key().into());
        }
        c.sizes.insert(
            k.key().into(),
            n(&format!("size_{}", k.key()), 1, 100)? as usize,
        );
    }
    c.days = n("days", 1, 90)?;
    c.hour = n("hour", 0, 23)?;
    c.cooldown = n("cooldown", 0, 365)?;
    c.diversity = n("diversity", 1, 100)? as usize;
    c.forgotten_days = n("forgotten_days", 1, 3650)?;
    c.forgotten_plays = n("forgotten_plays", 1, 1000)? as u32;
    c.library_days = n("library_days", 1, 3650)?;
    c.library_plays = n("library_plays", 0, 100)? as u32;
    c.obscurity = n("obscurity", 0, 100)? as u32;
    c.discard_rating = n("discard_rating", 0, 4)? as u8;
    c.keep_rating = n("keep_rating", 1, 5)? as u8;
    ensure!(
        c.discard_rating < c.keep_rating,
        "The keep rating must be above the discard rating."
    );
    Ok(c)
}
pub(super) async fn save(
    State(app): State<App>,
    headers: HeaderMap,
    Form(f): Form<HashMap<String, String>>,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(c) = config(f) else {
        return message(
            StatusCode::BAD_REQUEST,
            theme(&headers),
            "Check the recommendation settings and try again.",
        );
    };
    let due = rec::next(&c, rec::now());
    if let Err(e) = app.store.rec_settings(scope(&app).await, c, due).await {
        return internal_error(e, theme(&headers));
    }
    app.rec_wake.notify_one();
    Redirect::to("/settings/recommendations").into_response()
}
pub(super) async fn listened(
    State(app): State<App>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> StatusCode {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN;
    }
    let Ok(inv) = app.usage.snapshot().await else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let url = format!("/library/audio/{token}");
    let Some(s) = inv.songs.iter().find(|s| s.url == url) else {
        return StatusCode::NOT_FOUND;
    };
    if app
        .store
        .rec_append(
            scope(&app).await,
            "player".into(),
            vec![(rec::now(), rec::local(s))],
        )
        .await
        .is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    StatusCode::NO_CONTENT
}

pub(super) async fn import(
    State(app): State<App>,
    headers: HeaderMap,
    mut form: axum::extract::Multipart,
) -> Response {
    let scope = scope(&app).await;
    let t = theme(&headers);
    let c = match app.store.rec_config(scope.clone()).await {
        Ok(c) => c,
        Err(e) => return internal_error(e, t),
    };
    if c.username.is_empty() {
        return message(
            StatusCode::BAD_REQUEST,
            t,
            "Save your ListenBrainz username before importing its history.",
        );
    }
    let result: Result<()> = async {
        let mut count = 0usize;
        let source = format!("lb:{}", c.username);
        let mut batch = vec![];
        while let Some(mut file) = form.next_field().await? {
            ensure!(file.name() == Some("months"), "Unexpected field");
            let mut line = vec![];
            while let Some(chunk) = file.chunk().await? {
                for segment in chunk.split_inclusive(|&b| b == b'\n') {
                    line.extend_from_slice(segment);
                    ensure!(line.len() < 1024 * 1024, "Oversized listen");
                    if line.last() == Some(&b'\n') {
                        if !line.iter().all(u8::is_ascii_whitespace) {
                            batch.push(import_line(&line)?);
                            count += 1;
                        }
                        line.clear();
                        if batch.len() >= 500 {
                            app.store
                                .rec_append(
                                    scope.clone(),
                                    source.clone(),
                                    std::mem::take(&mut batch),
                                )
                                .await?;
                        }
                    }
                }
            }
            if !line.iter().all(u8::is_ascii_whitespace) {
                batch.push(import_line(&line)?);
                count += 1;
            }
        }
        ensure!(count > 0, "Empty import");
        app.store.rec_append(scope, source, batch).await?;
        Ok(())
    }
    .await;
    if result.is_err() {
        return message(
            StatusCode::BAD_REQUEST,
            t,
            "Could not finish importing these listens. Check the JSONL files and retry. Previously imported events are kept.",
        );
    }
    Redirect::to("/discover").into_response()
}
fn import_line(line: &[u8]) -> Result<(i64, Song)> {
    let e = rec::providers::listen(&serde_json::from_slice(line)?).context("Invalid listen")?;
    ensure!(e.0 > 0 && e.0 <= rec::now(), "Invalid timestamp");
    Ok(e)
}
