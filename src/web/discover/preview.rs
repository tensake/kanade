use super::{collections::https_art, *};
use crate::recommendations::providers::Artist;

pub(in crate::web) async fn watch_artists(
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
    let cards = similar(&app, &seed, &channel).await;
    if cards.is_empty() {
        return StatusCode::NO_CONTENT.into_response();
    }
    Owner::new().with(|| Html(artist_cards(cards).to_html()).into_response())
}

async fn similar(app: &App, seed: &Song, channel: &str) -> Vec<(Artist, String)> {
    let config = app
        .store
        .rec_config(scope(app).await)
        .await
        .unwrap_or_default();
    let mut artists = app.providers.related(&config, seed, channel, 0).await;
    artists.retain(|artist| !config.artist_blacklisted(&artist.name));
    let mut cards = Vec::new();
    for artist in artists {
        let key = if crate::catalog::source::channel(&artist.channel) {
            format!("yt-{}", artist.channel)
        } else if artist.deezer > 0 {
            format!("dz-{}", artist.deezer)
        } else {
            continue;
        };
        let cached = app
            .store
            .rec_cached::<Artist>(format!("artist-card:{key}"))
            .await
            .ok()
            .flatten();
        let mut artist = artist;
        if artist.channel.is_empty()
            && let Some((_, cached)) = cached
        {
            artist.channel = cached.channel;
        }
        if app
            .store
            .rec_cache(format!("artist-card:{key}"), &artist)
            .await
            .is_ok()
        {
            cards.push((artist, format!("/discover/artists/{key}")));
        }
    }
    cards
}

fn artist_cards(cards: Vec<(Artist, String)>) -> impl IntoView {
    use aikyatchi::{Carousel, CarouselOptions};
    let cards = cards
        .into_iter()
        .map(|(artist, href)| {
            view! {
        <a class="release-card" href=href>
            <span class="track-thumbnail">
                {artist.image.starts_with("https://").then(|| view! {
                    <img data-song-artwork="" src=artist.image alt="" width="192" height="192"
                        loading="lazy" referrerpolicy="no-referrer" />
                })}
            </span>
            <strong>{artist.name}</strong>
        </a>
    }.into_any()
        })
        .collect::<Vec<_>>();
    view! {
        <Section flush=true>
            <div class="release-shelf" data-related-shelf="">
                <header class="ak-section-header"><h2>"Similar Artists"</h2></header>
                <Carousel label="Similar Artists"
                    options=CarouselOptions {
                        min_item_width: "8.5rem".into(),
                        previous_label: "Previous artists".into(),
                        next_label: "Next artists".into(),
                        status_format: "Artist {first} of {total}".into(),
                        ..Default::default()
                    }
                    children=Box::new(move || Fragment::new(cards)) />
            </div>
        </Section>
    }
}

async fn cached_artist(app: &App, key: &str) -> Result<Option<Artist>> {
    let valid = key
        .strip_prefix("yt-")
        .is_some_and(crate::catalog::source::channel)
        || key
            .strip_prefix("dz-")
            .is_some_and(|id| id.parse::<u64>().is_ok_and(|id| id > 0));
    if !valid {
        return Ok(None);
    }
    Ok(app
        .store
        .rec_cached::<Artist>(format!("artist-card:{key}"))
        .await?
        .map(|(_, artist)| artist))
}

async fn existing_source(app: &App, source: &Source) -> Result<Option<Response>> {
    Ok(app
        .store
        .watch_by_url(source.url())
        .await?
        .map(|id| Redirect::to(&format!("/watches/{id}")).into_response()))
}

async fn known_artist(app: &App, artist: &Artist) -> Result<Option<Response>> {
    if !crate::catalog::source::channel(&artist.channel) {
        return Ok(None);
    }
    if let Some(watch) = app
        .store
        .watched_artist(artist.channel.clone(), artist.name.clone())
        .await?
    {
        return Ok(Some(
            Redirect::to(&format!("/watches/{watch}")).into_response(),
        ));
    }
    existing_source(app, &Source::Artist(artist.channel.clone())).await
}

async fn enqueue_source(
    app: &App,
    source: Source,
    title: String,
    artwork: Option<String>,
) -> Result<Response> {
    let id = app
        .store
        .fetch_preview(source.url(), title, artwork)
        .await?;
    app.wake.notify_one();
    Ok(Redirect::to(&format!("/watches/{id}")).into_response())
}

async fn preview_page(
    app: &App,
    theme: ThemeId,
    name: String,
    kind: &'static str,
    artwork: Option<String>,
    action: String,
) -> Response {
    let watches = sidebar_watches(&app.store).await;
    Owner::new().with(|| {
        page(
            theme,
            kind,
            NavPage::Discover,
            watches.as_deref(),
            watch::collection_detail(name, kind, artwork, watch::fetch_button(action, None), ()),
        )
        .into_response()
    })
}

pub(in crate::web) async fn artist(
    State(app): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let result: Result<Response> = async {
        let Some(artist) = cached_artist(&app, &key).await? else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        if let Some(redirect) = known_artist(&app, &artist).await? {
            return Ok(redirect);
        }
        Ok(preview_page(
            &app,
            theme(&headers),
            artist.name,
            "Artist",
            https_art(artist.image),
            format!("/discover/artists/{key}"),
        )
        .await)
    }
    .await;
    result.unwrap_or_else(|error| internal_error(error, theme(&headers)))
}

pub(in crate::web) async fn fetch_artist(
    State(app): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let result: Result<Response> = async {
        let Some(mut artist) = cached_artist(&app, &key).await? else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        if !crate::catalog::source::channel(&artist.channel)
            && artist.deezer > 0
            && let Some(seed) = app.providers.artist_seed(artist.deezer).await?
            && let Some(match_) = app.providers.yt_match(&seed).await?
        {
            artist.channel = match_.channel;
        }
        if !crate::catalog::source::channel(&artist.channel) {
            return Ok(message(
                StatusCode::UNPROCESSABLE_ENTITY,
                theme(&headers),
                "Could not find a verified YouTube Music profile for this artist.",
            ));
        }
        app.store
            .rec_cache(format!("artist-card:{key}"), &artist)
            .await?;
        if let Some(redirect) = known_artist(&app, &artist).await? {
            return Ok(redirect);
        }
        enqueue_source(
            &app,
            Source::Artist(artist.channel),
            artist.name,
            https_art(artist.image),
        )
        .await
    }
    .await;
    result.unwrap_or_else(|error| internal_error(error, theme(&headers)))
}

async fn album_hint(app: &App, id: &str) -> Result<(String, Option<String>)> {
    let owner = scope(app).await;
    let config = app.store.rec_config(owner.clone()).await?;
    for kind in KINDS {
        let job = app.store.rec_job(owner.clone(), kind).await?;
        if let Some((_, song)) =
            playlist_tracks(&job, &config).find(|(_, song)| song.yt_album == id)
        {
            return Ok((song.album.clone(), track_art(song)));
        }
    }
    Ok(("Album".into(), None))
}

pub(in crate::web) async fn album(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !crate::catalog::source::album(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let result: Result<Response> = async {
        if let Some(redirect) = existing_source(&app, &Source::Album(id.clone())).await? {
            return Ok(redirect);
        }
        let (title, art) = album_hint(&app, &id).await?;
        Ok(preview_page(
            &app,
            theme(&headers),
            title,
            "Album",
            art,
            format!("/discover/albums/{id}"),
        )
        .await)
    }
    .await;
    result.unwrap_or_else(|error| internal_error(error, theme(&headers)))
}

pub(in crate::web) async fn fetch_album(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !crate::catalog::source::album(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let result: Result<Response> = async {
        let (title, art) = album_hint(&app, &id).await?;
        enqueue_source(&app, Source::Album(id), title, art).await
    }
    .await;
    result.unwrap_or_else(|error| internal_error(error, theme(&headers)))
}
