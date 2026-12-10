use std::{io::SeekFrom, sync::Arc};

use aikyatchi::{
    Button, ButtonSize, ButtonVariant, EmptyState, Link, MusicPlayerControls, SearchInput,
    SearchOptions,
};
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use leptos::prelude::*;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::worker::{
    playback::{AudioFile, artwork_url, decode_path},
    usage::LibrarySong,
};

use super::{App, CLOSE, NavPage, icon, internal_error, page, same_site, sidebar_watches, theme};

pub(super) const PLAY: &str = "m8 5 12 7-12 7z";
pub(super) const SONGS_PER_PAGE: usize = 60;

#[component]
pub(super) fn Player() -> impl IntoView {
    let noop = Callback::new(|()| {});
    let number = Callback::new(|_: f64| {});
    let annotations = super::navidrome::annotation_controls(None, None, true);
    view! {
        <aside class="floating-audio" aria-label="Now playing" data-audio-player="" hidden=true>
            <audio preload="none" data-player-media=""></audio>
            <MusicPlayerControls track_title=Signal::stored(String::new()) current_time=0.0 duration=0.0
                playing=false volume=1.0 on_play_toggle=noop on_previous=noop on_next=noop
                on_shuffle_toggle=noop on_repeat_toggle=noop on_seek=number on_volume_change=number on_mute_toggle=noop />
            {annotations}
            <p class="floating-audio-error" data-player-error="" role="status" hidden=true></p>
            <div class="floating-audio-close">
                <Button variant=ButtonVariant::Ghost size=ButtonSize::Small icon=icon(CLOSE)
                    accessible_label="Close player" attr:data-player-close="" />
            </div>
        </aside>
    }
}

pub(super) fn video_thumbnail(id: &str) -> Option<String> {
    crate::catalog::source::video(id).then(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"))
}

#[component]
pub(super) fn TrackCover(
    title: String,
    #[prop(optional)] artist: String,
    #[prop(optional)] album: String,
    url: Option<String>,
    mime: Option<&'static str>,
    #[prop(optional_no_strip)] thumbnail: Option<String>,
    #[prop(optional_no_strip)] video_artwork: Option<String>,
) -> impl IntoView {
    let label = format!("Play {title}");
    let hidden = url.is_none();
    let local = url.as_deref().and_then(artwork_url);
    let fallback = thumbnail.as_ref().and(local.clone());
    let local_artwork = (thumbnail.is_none() && local.is_some()).then_some("");
    let video_fallback = (thumbnail.is_some() || local.is_some())
        .then(|| video_artwork.clone())
        .flatten();
    let artwork = thumbnail.or(local).or(video_artwork);
    view! {
        <span class="track-thumbnail song-cover">
            {artwork.map(|src| view! {
                <img data-song-artwork="" data-artwork-fallback=fallback data-video-artwork=video_fallback data-local-artwork=local_artwork
                    src=src alt="" width="80" height="80"
                    loading="lazy" referrerpolicy="no-referrer" />
            })}
            <a class="song-cover-play" href=url data-play-track="" data-title=title
                data-artist=artist data-album=album data-mime=mime aria-label=label hidden=hidden>
                {icon(PLAY).run()}
            </a>
        </span>
    }
}

#[derive(Deserialize)]
pub(super) struct SongQuery {
    q: Option<String>,
    page: Option<usize>,
}

impl SongQuery {
    pub(super) fn text(&self) -> String {
        self.q
            .as_deref()
            .unwrap_or_default()
            .trim()
            .chars()
            .take(120)
            .collect()
    }

    pub(super) fn page(&self) -> usize {
        self.page.unwrap_or(1).max(1)
    }
}

pub(super) fn song_credit(song: &LibrarySong) -> String {
    match (song.artist.is_empty(), song.album.is_empty()) {
        (false, false) => format!("{} · {}", song.artist, song.album),
        (false, true) => song.artist.clone(),
        (true, false) => song.album.clone(),
        _ => String::new(),
    }
}

pub(super) fn song_row(
    song: Arc<LibrarySong>,
    navidrome: &crate::navidrome::Catalog,
) -> impl IntoView + use<> {
    let credit = song_credit(&song);
    let annotations = super::navidrome::song_annotations(
        Some(&song.url),
        navidrome.song_for_url(&song.url, &song.title, &song.artist, &song.album),
    );
    view! {
        <li class="library-song" data-song-entry="">
            <TrackCover title=song.title.clone() artist=song.artist.clone() album=song.album.clone()
                url=Some(song.url.clone()) mime=Some(song.mime) />
            <div class="library-song-info">
                <strong>{song.title.clone()}</strong>
                <span class="library-song-credit">{credit}</span>
            </div>
            {annotations}
        </li>
    }
}

pub(super) async fn songs(
    State(app): State<App>,
    Query(query): Query<SongQuery>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    let (inventory, watches) = tokio::join!(app.usage.snapshot(), sidebar_watches(&app.store));
    let inventory = match inventory {
        Ok(inventory) => inventory,
        Err(error) => return internal_error(error, theme),
    };
    let query_text = query.text();
    let matching = match inventory.search(&query_text).await {
        Ok(matching) => matching,
        Err(error) => return internal_error(error, theme),
    };
    let last_page = matching.songs.len().div_ceil(SONGS_PER_PAGE).max(1);
    let requested = query.page().min(last_page);
    let fallback = matching.fallback;
    let offset = requested.saturating_sub(1).saturating_mul(SONGS_PER_PAGE);
    let entries: Vec<_> = matching
        .songs
        .into_iter()
        .skip(offset)
        .take(SONGS_PER_PAGE)
        .collect();
    let has_next = requested < last_page;
    let url = |number: usize| {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("q", &query_text)
            .append_pair("page", &number.to_string())
            .finish();
        format!("/library/songs?{query}")
    };
    let previous = (requested > 1).then(|| url(requested - 1));
    let next = has_next.then(|| url(requested + 1));
    let navidrome = super::navidrome::page_catalog(&app, &headers).await;
    Owner::new().with(|| {
        let empty = entries.is_empty();
        let rows = entries.into_iter().map(|song| song_row(song, &navidrome)).collect_view();
        page(theme, "Library songs", NavPage::Library, watches.as_deref(), view! {
            <main class="app-main">
                <Link href="/".to_owned()>"Back to Library"</Link>
                <header class="page-heading"><h1>"Songs"</h1></header>
                <search class="library-song-search">
                    <SearchInput id="library-song-query" label="Search songs"
                        action="/library/songs" value=Signal::stored(query_text)
                        options=SearchOptions {
                            placeholder: "Search songs, artists or albums".into(),
                            max_recents: 0,
                            ..Default::default()
                        } />
                </search>
                {fallback.then(|| view! { <p>"Closest tracks in your library"</p> })}
                {if empty {
                    view! { <EmptyState title="No songs found" /> }.into_any()
                } else {
                    view! { <ul class="library-song-list" data-player-queue="" role="list">{rows}</ul> }.into_any()
                }}
                {(previous.is_some() || next.is_some()).then(|| view! {
                    <nav class="library-song-pages" aria-label="Song pages">
                        {previous.map(|href| view! { <Link href=href>"Previous page"</Link> })}
                        {next.map(|href| view! { <Link href=href>"Next page"</Link> })}
                    </nav>
                })}
            </main>
        }).into_response()
    })
}

#[derive(Deserialize)]
pub(super) struct AudioQuery {
    #[serde(default)]
    compatible: bool,
}

pub(super) async fn audio(
    State(app): State<App>,
    Path(token): Path<String>,
    Query(query): Query<AudioQuery>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    match app.playback.open(&token, query.compatible).await {
        Ok(Some(source)) => stream(source, &method, &headers).await,
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            eprintln!("Open library audio: {error:#}");
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "Could not prepare this song",
            )
                .into_response()
        }
    }
}

pub(super) async fn artwork(State(app): State<App>, Path(token): Path<String>) -> Response {
    let cache = (header::CACHE_CONTROL, "private, max-age=300");
    match app.playback.artwork(&token).await {
        Ok(Some(art)) => ([(header::CONTENT_TYPE, art.mime), cache], art.data).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, [cache]).into_response(),
        Err(error) => {
            eprintln!("Read track artwork: {error:#}");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

pub(super) async fn played(
    State(app): State<App>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> StatusCode {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN;
    }
    let Some(relative) = decode_path(&token) else {
        return StatusCode::NOT_FOUND;
    };
    match app
        .store
        .record_watch_playback(&app.music_root.join(relative))
        .await
    {
        Ok(true) => StatusCode::OK,
        Ok(false) => StatusCode::NO_CONTENT,
        Err(error) => {
            eprintln!("Record watch playback: {error:#}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

pub(super) async fn report_playback(
    State(app): State<App>,
    Path(token): Path<String>,
    Json(report): Json<crate::navidrome::PlaybackReport>,
) -> StatusCode {
    match app.navidrome.report(&app.usage, &token, report).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(error) => {
            eprintln!("Report playback to Navidrome: {error:#}");
            StatusCode::BAD_GATEWAY
        }
    }
}

async fn stream(source: AudioFile, method: &Method, headers: &HeaderMap) -> Response {
    let mut file = tokio::fs::File::from_std(source.file);
    let Ok(metadata) = file.metadata().await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let length = metadata.len();
    let response = Response::builder()
        .header(header::CONTENT_TYPE, source.mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-content-type-options", "nosniff");
    let range = if method == Method::GET && !headers.contains_key(header::IF_RANGE) {
        headers.get(header::RANGE)
    } else {
        None
    };
    let (response, start, count) = if let Some(range) = range {
        let range = range
            .to_str()
            .ok()
            .and_then(|range| http_range_header::parse_range_header(range).ok())
            .and_then(|parsed| parsed.validate(length).ok());
        match range.as_deref() {
            Some([range]) if length > 0 => {
                let (start, end) = (*range.start(), *range.end());
                (
                    response.status(StatusCode::PARTIAL_CONTENT).header(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{length}"),
                    ),
                    start,
                    end - start + 1,
                )
            }
            Some(ranges) if ranges.len() > 1 => (response, 0, length),
            _ => {
                return response
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{length}"))
                    .body(Body::empty())
                    .expect("valid audio range response");
            }
        }
    } else {
        (response, 0, length)
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        if start > 0 && file.seek(SeekFrom::Start(start)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Body::from_stream(ReaderStream::new(file.take(count)))
    };
    response
        .header(header::CONTENT_LENGTH, count)
        .body(body)
        .expect("valid audio response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn supports_open_ended_suffix_and_invalid_ranges() -> anyhow::Result<()> {
        let temp = tempfile::NamedTempFile::new()?;
        std::fs::write(temp.path(), b"0123456789")?;
        let source = || -> std::io::Result<AudioFile> {
            Ok(AudioFile {
                file: temp.reopen()?,
                mime: "audio/mpeg",
            })
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, "bytes=3-".parse()?);
        let response = stream(source()?, &Method::GET, &headers).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 3-9/10");
        assert_eq!(
            to_bytes(response.into_body(), 10).await?.as_ref(),
            b"3456789"
        );

        headers.insert(header::RANGE, "bytes=-2".parse()?);
        let response = stream(source()?, &Method::GET, &headers).await;
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 8-9/10");
        assert_eq!(to_bytes(response.into_body(), 10).await?.as_ref(), b"89");

        headers.insert(header::RANGE, "bytes=20-".parse()?);
        let response = stream(source()?, &Method::GET, &headers).await;
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes */10");
        let head = stream(source()?, &Method::HEAD, &headers).await;
        assert_eq!(head.headers()[header::CONTENT_LENGTH], "10");
        assert!(to_bytes(head.into_body(), 10).await?.is_empty());
        Ok(())
    }
}
