use std::sync::Arc;

use aikyatchi::{EmptyState, Link};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use leptos::prelude::*;

use crate::worker::{playback::artwork_url, usage::LibrarySong};

use super::player::{SONGS_PER_PAGE, SongQuery, TrackCover, song_credit, song_row};
use super::{App, NavPage, REMOVE, icon, internal_error, page_with_search, sidebar_watches, theme};

const MAGNIFY: &str = "M21 21l-4.4-4.4M18 11a7 7 0 1 1-14 0 7 7 0 0 1 14 0Z";
const HISTORY: &str = "M3 12a9 9 0 1 1 2.6 6.4M3 6v6h6m3-5v5l3 2";

pub(super) fn form(query: String) -> impl IntoView {
    view! {
        <div class="app-search-bar">
            <form class="global-search" method="get" action="/search" role="search"
                aria-label="Library search" data-global-search="">
                <div class="global-search-field">
                    <label for="global-search-query" class="ak-visually-hidden">"Search songs, albums and artists"</label>
                    <button type="submit" aria-label="Search">{icon(MAGNIFY).run()}</button>
                    <input id="global-search-query" name="q" type="search" value=query maxlength="120"
                        autocomplete="off" spellcheck="false" enterkeyhint="search"
                        placeholder="Search songs, albums and artists" required />
                </div>
                <div class="search-history" data-search-history="" inert=true>
                    <div class="search-history-content">
                        <p id="search-history-title">"Recent searches"</p>
                        <ul role="list" aria-labelledby="search-history-title"></ul>
                    </div>
                    <template data-search-history-item="">
                        <li>
                            <button class="search-history-query" type="button">
                                {icon(HISTORY).run()}<span></span>
                            </button>
                            <button class="search-history-remove" type="button">{icon(REMOVE).run()}</button>
                        </li>
                    </template>
                </div>
            </form>
        </div>
    }
}

pub(super) async fn results(
    State(app): State<App>,
    Query(query): Query<SongQuery>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    let query_text = query.text();
    let watches = sidebar_watches(&app.store).await;
    let (matches, fallback) = if query_text.is_empty() {
        (Vec::new(), false)
    } else {
        let inventory = match app.usage.snapshot().await {
            Ok(inventory) => inventory,
            Err(error) => return internal_error(error, theme),
        };
        match inventory.search(&query_text).await {
            Ok(matching) => (matching.songs, matching.fallback),
            Err(error) => return internal_error(error, theme),
        }
    };
    let last_page = matches.len().div_ceil(SONGS_PER_PAGE).max(1);
    let requested = query.page().min(last_page);
    let offset = requested.saturating_sub(1).saturating_mul(SONGS_PER_PAGE);
    let mut matches = matches.into_iter().skip(offset).take(SONGS_PER_PAGE);
    let featured = if requested == 1 { matches.next() } else { None };
    let prominent = if featured.is_some() {
        matches.by_ref().take(3).collect()
    } else {
        Vec::new()
    };
    let remaining: Vec<_> = matches.collect();
    let link = |number: usize| {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("q", &query_text)
            .append_pair("page", &number.to_string())
            .finish();
        format!("/search?{query}")
    };
    let previous = (requested > 1 && !query_text.is_empty()).then(|| link(requested - 1));
    let next = (requested < last_page).then(|| link(requested + 1));
    let empty = featured.is_none() && remaining.is_empty();
    let empty_title = if query_text.is_empty() {
        "Search your library"
    } else {
        "No tracks in your library"
    };
    let description = if query_text.is_empty() {
        "Enter a song, album, or artist name."
    } else {
        "Add music to your library to search for tracks."
    };

    Owner::new().with(|| {
        let heading = if query_text.is_empty() { "Search".to_owned() } else { format!("Results for “{query_text}”") };
        let show_tracks = !remaining.is_empty();
        let rows = remaining.into_iter().map(song_row).collect_view();
        page_with_search(theme, "Search", NavPage::Library, watches.as_deref(), &query_text, view! {
            <main class="app-main search-results">
                <h1>{heading}</h1>
                {if empty {
                    view! { <EmptyState title=empty_title description=description /> }.into_any()
                } else {
                    view! {
                        <div data-player-queue="">
                            {featured.map(|song| featured_match(song, prominent, fallback))}
                            {show_tracks.then(|| view! {
                                <section class="search-matches" aria-labelledby="search-matches-title">
                                    <h2 id="search-matches-title">"Tracks"</h2>
                                    <ul class="library-song-list" role="list">{rows}</ul>
                                </section>
                            })}
                        </div>
                    }.into_any()
                }}
                {(previous.is_some() || next.is_some()).then(|| view! {
                    <nav class="library-song-pages" aria-label="Search results pages">
                        {previous.map(|href| view! { <Link href=href>"Previous page"</Link> })}
                        {next.map(|href| view! { <Link href=href>"Next page"</Link> })}
                    </nav>
                })}
            </main>
        }).into_response()
    })
}

fn featured_match(
    song: Arc<LibrarySong>,
    more: Vec<Arc<LibrarySong>>,
    fallback: bool,
) -> impl IntoView {
    let has_more = !more.is_empty();
    let rows = more.into_iter().map(song_row).collect_view();
    let credit = song_credit(&song);
    view! {
        <section class="search-feature" aria-labelledby="search-feature-title">
            <h2 id="search-feature-title">{if fallback { "Closest track" } else { "Top match" }}</h2>
            <div class="search-feature-panel" data-more-matches=has_more.then_some("")>
                {artwork_url(&song.url).map(|src| view! {
                    <img class="search-feature-backdrop" data-song-artwork="" src=src alt="" loading="lazy" />
                })}
                <div class="search-featured-song" data-song-entry="">
                    <TrackCover title=song.title.clone() artist=song.artist.clone() album=song.album.clone()
                        url=Some(song.url.clone()) mime=Some(song.mime) />
                    <div>
                        <h3>{song.title.clone()}</h3>
                        <p>{if credit.is_empty() { "Song".to_owned() } else { format!("Song · {credit}") }}</p>
                    </div>
                </div>
                {has_more.then(|| view! {
                    <ul class="library-song-list search-feature-matches" role="list" aria-label="More tracks">{rows}</ul>
                })}
            </div>
        </section>
    }
}
