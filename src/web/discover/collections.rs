use super::*;

pub(super) fn playlist_url(kind: Kind) -> String {
    format!("/discover/playlists/{}", kind.key())
}

pub(super) fn collection_url(kind: &str, id: &str) -> String {
    format!(
        "/discover/navidrome/{kind}/{}",
        percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC)
    )
}

pub(in crate::web) async fn generated_playlist(
    State(app): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
    Query(query): Query<DiscoverQuery>,
) -> Response {
    let Some(kind) = Kind::parse(&key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let owner = scope(&app).await;
    let result: Result<_> = async {
        let job = app.store.rec_job(owner.clone(), kind).await?;
        let config = app.store.rec_config(owner).await?;
        Ok((job, config))
    }
    .await;
    let (job, config) = match result {
        Ok(value) => value,
        Err(error) => return internal_error(error, theme(&headers)),
    };
    if playlist_tracks(&job, &config).next().is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let watches = sidebar_watches(&app.store).await;
    let notice = match query.notice.as_deref() {
        Some("feedback") => Some("Feedback saved."),
        Some("acquire") => Some("Acquisition requested."),
        _ => None,
    };
    Owner::new().with(|| {
        let cover = playlist_tracks(&job, &config).find_map(|(_, song)| track_art(song));
        let rows = playlist_tracks(&job, &config)
            .map(|(position, song)| track(song.clone(), position, Some((kind, job.generation))))
            .collect_view();
        let contents = watch::songs_section(view! {
            {notice.map(|text| view! {<p role="status">{text}</p>})}
            <ol class="discover-tracks" data-player-queue="">{rows}</ol>
        });
        page(
            theme(&headers),
            "Playlist",
            NavPage::Discover,
            watches.as_deref(),
            watch::collection_detail(kind.name().into(), "Playlist", cover, (), contents),
        )
        .into_response()
    })
}

pub(in crate::web) async fn remote_collection(
    State(app): State<App>,
    Path((kind, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !matches!(kind.as_str(), "album" | "playlist") || id.is_empty() || id.len() > 256 {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(account) = app.navidrome.recommendation_account().await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let album = kind == "album";
    let collection = match app.navidrome.collection(&account, &id, album).await {
        Ok(collection) => collection,
        Err(error) => {
            eprintln!("Load Navidrome collection: {error:#}");
            return message(
                StatusCode::BAD_GATEWAY,
                theme(&headers),
                "Could not load this collection from Navidrome.",
            );
        }
    };
    let watches = sidebar_watches(&app.store).await;
    Owner::new().with(|| {
        let cover = collection.songs.iter().find_map(track_art);
        let rows = collection
            .songs
            .into_iter()
            .enumerate()
            .map(|(position, song)| track(song, position, None))
            .collect_view();
        let contents = watch::songs_section(view! {
            <ol class="discover-tracks" data-player-queue="">{rows}</ol>
        });
        page(
            theme(&headers),
            if album { "Album" } else { "Playlist" },
            NavPage::Discover,
            watches.as_deref(),
            watch::collection_detail(
                collection.name,
                if album { "Album" } else { "Playlist" },
                cover,
                (),
                contents,
            ),
        )
        .into_response()
    })
}

#[derive(Deserialize)]
pub(in crate::web) struct StreamQuery {
    #[serde(default)]
    compatible: bool,
}

pub(in crate::web) async fn listened(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> StatusCode {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN;
    }
    if id.is_empty() || id.len() > 256 {
        return StatusCode::NOT_FOUND;
    }
    match app.navidrome.scrobble_stream(&id).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::BAD_GATEWAY,
    }
}

pub(in crate::web) async fn stream(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<StreamQuery>,
) -> Response {
    if id.is_empty() || id.len() > 256 {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(upstream) = app
        .navidrome
        .stream(&id, headers.get(header::RANGE), query.compatible)
        .await
    else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let upstream_headers = upstream.headers();
    if upstream.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        if let Some(value) = upstream_headers.get(header::CONTENT_RANGE) {
            response
                .headers_mut()
                .insert(header::CONTENT_RANGE, value.clone());
        }
        return response;
    }
    let is_media = upstream_headers
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|kind| {
            kind.starts_with("audio/")
                || kind.starts_with("video/")
                || matches!(kind, "application/octet-stream" | "application/ogg")
        });
    if !is_media {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let mut response = Response::builder().status(upstream.status());
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
    ] {
        if let Some(value) = upstream_headers.get(&name) {
            response = response.header(name, value);
        }
    }
    response
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(axum::body::Body::from_stream(upstream.bytes_stream()))
        .expect("valid stream response")
}
#[derive(Deserialize)]
pub(in crate::web) struct Cover {
    id: String,
}
pub(in crate::web) async fn artwork(State(app): State<App>, Query(q): Query<Cover>) -> Response {
    if q.id.len() > 256 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match app.navidrome.recommendation_artwork(&q.id).await {
        Ok((kind, data)) => ([(header::CONTENT_TYPE, kind)], data).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}
pub(super) fn https_art(url: String) -> Option<String> {
    url.starts_with("https://").then_some(url)
}

pub(super) fn track_art(s: &Song) -> Option<String> {
    if s.art.starts_with("https://") || s.art.starts_with("/discover/artwork?") {
        Some(s.art.clone())
    } else {
        crate::worker::playback::artwork_url(&s.local).or_else(|| player::video_thumbnail(&s.video))
    }
}
fn track(s: Song, position: usize, generation: Option<(Kind, i64)>) -> impl IntoView {
    let url = if !s.local.is_empty() {
        Some(s.local.clone())
    } else if !s.remote.is_empty() {
        Some(format!(
            "/discover/stream/{}",
            percent_encoding::utf8_percent_encode(&s.remote, percent_encoding::NON_ALPHANUMERIC)
        ))
    } else {
        None
    };
    let art = s
        .art
        .starts_with("https://")
        .then(|| s.art.clone())
        .or_else(|| {
            s.art
                .starts_with("/discover/artwork?")
                .then(|| s.art.clone())
        });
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
    let can_acquire = generation.is_some_and(|(kind, _)| kind.external())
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
    let album = if !s.remote_album.is_empty() {
        Some(collection_url("album", &s.remote_album))
    } else if crate::catalog::source::album(&s.yt_album) {
        Some(format!("/discover/albums/{}", s.yt_album))
    } else {
        None
    };

    view! {
        <li class="library-song" data-song-entry="" data-playlist-position=position.to_string()>
            <player::TrackCover title=s.title.clone() artist=s.artist.clone() album=s.album.clone()
                url=url mime=mime thumbnail=art video_artwork=player::video_thumbnail(&s.video)/>
            <div class="library-song-info">
                <strong>{s.title}</strong>
                <span>{s.artist}{(!s.album.is_empty()).then(|| match album {
                    Some(href) => view! { " · "<a href=href>{s.album}</a> }.into_any(),
                    None => format!(" · {}", s.album).into_any(),
                })}</span>
                {(!reasons.is_empty()).then(|| view! {<small>{reasons}</small>})}
                <small>{status}{rating}{(!sources.is_empty()).then(||format!(" · {sources}"))}</small>
                {generation.map(|(kind, id)| view! {<details>
                    <summary>"Track actions"</summary>
                    <form method="post" action=format!("/discover/{}/{id}/{position}",kind.key()) class="discover-actions">
                        <button name="action" value="more">"More like this"</button>
                        <button name="action" value="song">"Not interested in song"</button>
                        <button name="action" value="artist">"Not interested in artist"</button>
                        {fav.then(||view!{<button name="action" value="favourite">"Favourite"</button>})}
                        {can_acquire.then(||view!{<button name="action" value="acquire">"Acquire track"</button>})}
                    </form>
                </details>})}
            </div>
        </li>
    }
}

pub(in crate::web) async fn deezer_album(
    State(app): State<App>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Response {
    let (title, cover, mut songs) = match app.providers.deezer_album(id).await {
        Ok(album) => album,
        Err(error) => {
            eprintln!("Load Deezer album {id}: {error:#}");
            return message(
                StatusCode::BAD_GATEWAY,
                theme(&headers),
                "Could not load this album from Deezer.",
            );
        }
    };
    let account = app.navidrome.recommendation_account().await;
    let (inventory, remote, watches) = tokio::join!(
        app.usage.snapshot(),
        async {
            match account.as_deref() {
                Some(account) => app
                    .navidrome
                    .recommendation_library(account, &app.music_root)
                    .await
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        },
        sidebar_watches(&app.store)
    );
    let candidates = inventory
        .as_ref()
        .ok()
        .into_iter()
        .flat_map(|inventory| inventory.songs.iter().map(|song| rec::local(song)))
        .chain(remote)
        .collect();
    rec::match_collection(&mut songs, candidates);
    Owner::new().with(|| {
        let rows = songs
            .into_iter()
            .enumerate()
            .map(|(position, song)| track(song, position, None))
            .collect_view();
        page(
            theme(&headers),
            "Album",
            NavPage::Discover,
            watches.as_deref(),
            watch::collection_detail(
                title,
                "Album",
                https_art(cover),
                (),
                watch::songs_section(
                    view! {<ol class="discover-tracks" data-player-queue="">{rows}</ol>},
                ),
            ),
        )
        .into_response()
    })
}

pub(in crate::web) async fn resolve_album(
    State(app): State<App>,
    Path((key, generation, position)): Path<(String, i64, usize)>,
    headers: HeaderMap,
) -> Response {
    let Some(kind) = Kind::parse(&key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let result: Result<Response> = async {
        let owner = scope(&app).await;
        let job = app.store.rec_job(owner.clone(), kind).await?;
        let config = app.store.rec_config(owner).await?;
        let Some((_, song)) = playlist_tracks(&job, &config)
            .find(|(index, _)| *index == position && job.generation == generation)
        else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        if let Ok(track) = song.deezer.parse::<u64>()
            && let Ok(Some(id)) = app.providers.deezer_album_for_track(track).await
        {
            return Ok(Redirect::to(&format!("/discover/deezer-albums/{id}")).into_response());
        }
        if let Ok(Some(hit)) = app.providers.yt_match(song).await
            && crate::catalog::source::album(&hit.yt_album)
        {
            return Ok(Redirect::to(&format!("/discover/albums/{}", hit.yt_album)).into_response());
        }
        let watches = sidebar_watches(&app.store).await;
        Ok(Owner::new().with(|| {
            page(
                theme(&headers),
                "Album",
                NavPage::Discover,
                watches.as_deref(),
                watch::collection_detail(
                    song.album.clone(),
                    "Album",
                    track_art(song),
                    (),
                    view! {<Section><p>"Album details are unavailable."</p></Section>},
                ),
            )
            .into_response()
        }))
    }
    .await;
    result.unwrap_or_else(|error| internal_error(error, theme(&headers)))
}
