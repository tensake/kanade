use super::*;
use crate::recommendations::{self as rec, model::*, providers::Artist};
use crate::store::recommendations::Job;
use anyhow::{Context, Result, ensure};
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
pub(super) async fn discover(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<DiscoverQuery>,
) -> Response {
    let t = theme(&headers);
    let watches = sidebar_watches(&app.store).await;
    let owner = scope(&app).await;
    let result: Result<_> = async {
        let c = app.store.rec_config(owner.clone()).await?;
        let mut sections = vec![];
        for k in KINDS {
            let j = app.store.rec_job(owner.clone(), k).await?;
            sections.push((k, j, c.disabled.contains(k.key())))
        }
        Ok((sections, c))
    }
    .await;
    let notice = match query.notice.as_deref() {
        Some("feedback") => Some("Feedback saved."),
        Some("acquire") => Some("Acquisition requested."),
        _ => None,
    };
    let (sections, config) = match result {
        Ok(v) => v,
        Err(e) => return internal_error(e, t),
    };
    Owner::new()
        .with(|| {
            let mut sections = sections
                .into_iter()
                .map(|(k, j, disabled)| playlist(k, j, disabled, &config));
            let weekly = sections.next();
            let rediscover = sections.by_ref().take(3).collect_view();
            let gems = sections.next();
            page(
                t,
                "Discover",
                NavPage::Discover,
                watches.as_deref(),
                view! {
                    <main class="app-main discover">
                        <header class="page-heading">
                            <h1>"Discover"</h1>
                            <a href="/settings/recommendations">"Recommendation settings"</a>
                        </header>
                        {notice.map(|text|view!{<p role="status">{text}</p>})}
                {weekly}
                        <section class="rediscover"><h2>"Rediscover"</h2>{rediscover}</section>
                        {gems}
                    </main>
                },
            )
        })
        .into_response()
}
fn playlist(k: Kind, j: Job, disabled: bool, config: &Config) -> impl IntoView + use<> {
    let tracks: Vec<_> = j
        .playlist
        .tracks
        .into_iter()
        .enumerate()
        .filter(|(_, song)| !config.artist_blacklisted(&song.artist))
        .collect();
    let count = tracks.len();
    let id = j.generation;
    let action = format!("/discover/{}/generate", k.key());
    let updated = (j.updated > 0).then(|| format!("Updated {}", date(j.updated)));
    let due: String = if disabled {
        "Scheduled updates off".into()
    } else {
        "First generation pending".into()
    };
    let refresh = (!disabled && j.due > 0)
        .then(|| chrono::DateTime::from_timestamp(j.due, 0))
        .flatten()
        .map(|time| (time.to_rfc3339(), date(j.due)));
    let busy = matches!(
        j.status.as_str(),
        "Generating" | "Queued" | "Preparing downloads"
    );
    let cover = tracks.iter().find_map(|(_, song)| track_art(song));
    let contents = if count == 0 {
        let text = if id == 0 {
            "Your first playlist will appear here."
        } else if k == Kind::Nostalgia {
            "More dated listening history is needed for this playlist."
        } else {
            "No eligible tracks in this generation."
        };
        view! {<p>{text}</p>}.into_any()
    } else {
        let tracks = tracks
            .into_iter()
            .map(|(i, s)| track(k, id, i, s))
            .collect_view();
        view!{<details><summary>"View tracks"</summary><ol class="discover-tracks" data-player-queue="">{tracks}</ol></details>}.into_any()
    };
    let heading = if k.external() {
        view! {<h2>{k.name()}</h2>}.into_any()
    } else {
        view! {<h3>{k.name()}</h3>}.into_any()
    };
    view! {
        <section class="discover-playlist ak-stack" id=k.key()>
            <header class="discover-heading">
                {cover.map(|url|view!{<img src=url alt="" width="80" height="80" loading="lazy"/>})}
                <div>{heading}<p>{k.description()}</p>
                    <small>{format!("{count} tracks · ")}{match refresh {
                        Some((iso, date)) => view!{<time datetime=iso data-rec-refresh="" title=date.clone()>{format!("Next refresh {date}")}</time>}.into_any(),
                        None => due.into_any(),
                    }}{updated.map(|u|format!(" · {u}"))}</small>
                </div>
            </header>
            {(!j.playlist.period.is_empty()).then(||view!{<p>{format!("Listening period · {}",j.playlist.period)}</p>})}
            <form action=action method="post" data-rec-pending=busy.then_some("")>
                <button class="ak-button" disabled=busy>"Regenerate"</button>" "<span role="status">{j.status}</span>
            </form>
            {contents}
        </section>
    }
}
#[derive(Deserialize)]
pub(super) struct Cover {
    id: String,
}
pub(super) async fn artwork(State(app): State<App>, Query(q): Query<Cover>) -> Response {
    if q.id.len() > 256 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match app.navidrome.recommendation_artwork(&q.id).await {
        Ok((kind, data)) => ([(header::CONTENT_TYPE, kind)], data).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}
fn track_art(s: &Song) -> Option<String> {
    if s.art.starts_with("https://") || s.art.starts_with("/discover/artwork?") {
        Some(s.art.clone())
    } else {
        crate::worker::playback::artwork_url(&s.local)
    }
}
fn track(k: Kind, id: i64, i: usize, s: Song) -> impl IntoView {
    let url = (!s.local.is_empty()).then(|| s.local.clone());
    let art = track_art(&s);
    let status = if s.temporary && s.owned() {
        "Temporary trial".into()
    } else if !s.acquisition.is_empty() {
        s.acquisition.clone()
    } else if s.owned() {
        "In library".into()
    } else {
        "Recommendation only".into()
    };
    let rating = (s.rating > 0 || s.favourite).then(|| {
        if s.favourite {
            " · Favourited in Navidrome".to_owned()
        } else {
            format!(" · {} stars in Navidrome", s.rating)
        }
    });
    let sources = s.sources.iter().cloned().collect::<Vec<_>>().join(", ");
    let reasons = s.reasons.iter().cloned().collect::<Vec<_>>().join(" ");
    let can_acquire = k.external()
        && !s.owned()
        && s.job.is_none()
        && !matches!(
            s.acquisition.as_str(),
            "Pending" | "Requested" | "Scan requested" | "Awaiting library scan"
        );
    let fav = !s.remote.is_empty();
    let mime = s
        .local
        .strip_prefix("/library/audio/")
        .and_then(crate::worker::playback::decode_path)
        .and_then(|p| crate::worker::playback::mime(&p));
    let credit = if s.album.is_empty() {
        s.artist.clone()
    } else {
        format!("{} · {}", s.artist, s.album)
    };
    view! {
        <li class="library-song" data-song-entry="">
            <player::TrackCover title=s.title.clone() artist=s.artist.clone() album=s.album.clone()
                url=url mime=mime thumbnail=art/>
            <div class="library-song-info">
                <strong>{s.title}</strong><span>{credit}</span><small>{reasons}</small>
                <small>{status}{rating}{(!sources.is_empty()).then(||format!(" · {sources}"))}</small>
                <details>
                    <summary>"Track actions"</summary>
                    <form method="post" action=format!("/discover/{}/{id}/{i}",k.key()) class="discover-actions">
                        <button name="action" value="more">"More like this"</button>
                        <button name="action" value="song">"Not interested in song"</button>
                        <button name="action" value="artist">"Not interested in artist"</button>
                        {fav.then(||view!{<button name="action" value="favourite">"Favourite"</button>})}
                        {can_acquire.then(||view!{<button name="action" value="acquire">"Acquire track"</button>})}
                    </form>
                </details>
            </div>
        </li>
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
    Redirect::to("/discover").into_response()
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
    let success = if f.action == "acquire" {
        "/discover?notice=acquire"
    } else {
        "/discover?notice=feedback"
    };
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
        Ok(true) => Redirect::to(success).into_response(),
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
    let c = match app.store.rec_config(owner).await {
        Ok(c) => c,
        Err(e) => return internal_error(e, theme(&headers)),
    };
    let watches = sidebar_watches(&app.store).await;
    Owner::new().with(||settings_page(theme(&headers),"recommendations",watches.as_deref(),view!{<Section title="Recommendations" class="settings-panel"><form class="ak-stack discover-settings" action="/settings/recommendations" method="post"><fieldset><legend>"Providers"</legend>{check("deezer","Deezer",c.deezer)}{check("youtube","YouTube Music",c.youtube)}{check("listenbrainz","ListenBrainz",c.listenbrainz)}{check("musicbrainz","MusicBrainz metadata",c.musicbrainz)}<label>"ListenBrainz username"<input class="ak-input" name="username" maxlength="64" value=c.username/></label></fieldset>
 <fieldset><legend>"Weekly playlists"</legend>{KINDS.map(|k|view!{<div>{check(k.key(),k.name(),!c.disabled.contains(k.key()))}<label>"Tracks"<input class="ak-input" type="number" required name=format!("size_{}",k.key()) min="1" max="100" value=c.sizes[k.key()]/></label></div>}).collect_view()}</fieldset>
 <fieldset><legend>"Schedule"</legend>{number("days","Refresh interval in days (7 runs on Mondays)",c.days,1,90)}{number("hour","Hour in server timezone",c.hour,0,23)}{check("acquire","Download missing recommendations as temporary tracks",c.acquire)}</fieldset>
 <fieldset><legend>"Navidrome ratings"</legend>{number("discard_rating","Discard temporary tracks rated at or below",c.discard_rating.into(),0,4)}{number("keep_rating","Keep temporary tracks rated at or above",c.keep_rating.into(),1,5)}<p>"Favourites are always kept. Unrated tracks stay temporary."</p></fieldset>
 <fieldset><legend>"Artist blacklist"</legend><label for="artist-blacklist">"Artists to block, one per line"<textarea id="artist-blacklist" class="ak-input" name="artist_blacklist" rows="4" maxlength="8192">{c.artist_blacklist.iter().filter(|name| norm(name) != norm(PERMANENTLY_BLOCKED_ARTIST)).cloned().collect::<Vec<_>>().join("\n")}</textarea></label></fieldset>
 <details><summary>"Ranking and eligibility"</summary><fieldset><legend>"Track selection"</legend>{number("cooldown","Discovery cooldown in days",c.cooldown,0,365)}{number("diversity","Maximum tracks per artist",c.diversity as i64,1,100)}{number("forgotten_days","Forgotten Favourites minimum days since play",c.forgotten_days,1,3650)}{number("forgotten_plays","Forgotten Favourites minimum plays",c.forgotten_plays.into(),1,1000)}{number("library_days","Overlooked tracks minimum days since play",c.library_days,1,3650)}{number("library_plays","Overlooked tracks maximum plays",c.library_plays.into(),0,100)}{number("obscurity","Hidden Gems obscurity weight (%)",c.obscurity.into(),0,100)}</fieldset></details><button class="ak-button">"Save recommendation settings"</button></form>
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

pub(super) async fn watch_artists(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let watch = match app.store.watch(id).await {
        Ok(Some(w)) => w,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return internal_error(e, theme(&headers)),
    };
    let channel = match Source::parse(&watch.url) {
        Ok(Source::Artist(id)) => id,
        Ok(Source::Handle(_)) => String::new(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let tracks = app.store.tracks(id, true).await.unwrap_or_default();
    let name = watch.display_name();
    let track = tracks
        .iter()
        .find(|s| s.artist.as_deref().is_some_and(|a| norm(a) == norm(&name)))
        .or(tracks.first());
    let seed = Song {
        artist: name,
        title: track.map(|t| t.title.clone()).unwrap_or_default(),
        album: track.map(|t| t.album.clone()).unwrap_or_default(),
        duration: track.and_then(|t| t.duration).unwrap_or_default(),
        ..Default::default()
    };
    let cards = similar(&app, &seed, &channel, 0).await;
    let watches = sidebar_watches(&app.store).await;
    Owner::new()
        .with(|| {
            page(
                theme(&headers),
                "Similar Artists",
                NavPage::Watch(id),
                watches.as_deref(),
                view! {<main class="app-main">{artist_cards(cards)}</main>},
            )
        })
        .into_response()
}

pub(super) async fn similar(
    app: &App,
    seed: &Song,
    channel: &str,
    dz: u64,
) -> Vec<(Artist, String, bool)> {
    let c = app
        .store
        .rec_config(scope(app).await)
        .await
        .unwrap_or_default();
    let mut artists = app.providers.related(&c, seed, channel, dz).await;
    artists.retain(|artist| !c.artist_blacklisted(&artist.name));
    let inv = app.usage.snapshot().await.ok();
    let watches = app.store.watches().await.unwrap_or_default();
    let mut cards = vec![];
    for artist in artists {
        let key = if artist.deezer > 0 {
            format!("dz-{}", artist.deezer)
        } else {
            format!("yt-{}", artist.channel)
        };
        let _ = app
            .store
            .rec_cache(format!("artist-card:{key}"), &artist)
            .await;
        let watched = watches.iter().find(|w| {
            !artist.channel.is_empty()
                && Source::parse(&w.url) == Ok(Source::Artist(artist.channel.clone()))
        });
        let href = watched
            .map(|w| format!("/watches/{}", w.id))
            .unwrap_or_else(|| format!("/discover/artists/{key}"));
        let mut owned = false;
        if let Some(inv) = &inv {
            let mut checked = std::collections::BTreeSet::new();
            for s in inv
                .songs
                .iter()
                .filter(|s| norm(&s.artist) == norm(&artist.name))
            {
                if checked.insert(s.artist_id.clone())
                    && app.providers.identifies(&rec::local(s), &artist).await
                {
                    owned = true;
                    break;
                }
            }
        }
        cards.push((artist, href, owned));
    }
    cards
}
pub(super) fn artist_cards(cards: Vec<(Artist, String, bool)>) -> AnyView {
    view!{<section class="discover-playlist"><h2>"Similar Artists"</h2>{if cards.is_empty(){view!{<p>"No related artists available."</p>}.into_any()}else{view!{<ul class="related-artists">{cards.into_iter().map(|(a,href,owned)|view!{<li><a href=href>{a.image.starts_with("https://").then(||view!{<img src=a.image alt="" width="64" height="64" loading="lazy"/>})}<strong>{a.name}</strong></a><small>{if owned{"In library"}else{"Outside library"}}</small></li>}).collect_view()}</ul>}.into_any()}}</section>}.into_any()
}
pub(super) async fn artist(
    State(app): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Ok(Some((_, mut a))) = app
        .store
        .rec_cached::<Artist>(format!("artist-card:{key}"))
        .await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let config = app
        .store
        .rec_config(scope(&app).await)
        .await
        .unwrap_or_default();
    let mut seed = Song {
        artist: a.name.clone(),
        ..Default::default()
    };
    if a.deezer > 0
        && config.deezer
        && let Ok(Some(hit)) = app.providers.artist_seed(a.deezer).await
    {
        seed = hit;
        if config.youtube
            && a.channel.is_empty()
            && let Ok(Some(hit)) = app.providers.yt_match(&seed).await
        {
            a.channel = hit.channel;
        }
    }

    let related = similar(&app, &seed, &a.channel, a.deezer).await;
    let watches = sidebar_watches(&app.store).await;
    Owner::new().with(||page(theme(&headers),"Artist",NavPage::Discover,watches.as_deref(),view!{<main class="app-main"><header class="page-heading"><h1>{a.name.clone()}</h1></header>{a.image.starts_with("https://").then(||view!{<img alt="" src=a.image width="180" height="180"/>})}{if !a.channel.is_empty(){view!{<form method="post" action="/add"><input type="hidden" name="url" value=format!("https://music.youtube.com/channel/{}",a.channel)/><input type="hidden" name="label" value=a.name/><input type="hidden" name="enabled" value="on"/><button class="ak-button">"Monitor artist"</button></form>}.into_any()}else{view!{<a href=format!("https://www.deezer.com/artist/{}",a.deezer)>"Open artist on Deezer"</a>}.into_any()}}{artist_cards(related)}</main>})).into_response()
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
