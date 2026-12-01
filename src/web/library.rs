use aikyatchi::{Counter, CounterOptions, EmptyState, Link, Section};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use leptos::prelude::*;

use crate::{catalog::source::Source, worker::doctor::Doctor};

use super::{App, doctor::RunList, internal_error, page, theme, watch_kind, watch_name};

pub(super) async fn page_view(State(app): State<App>, headers: HeaderMap) -> Response {
    let theme = theme(&headers);
    let watches = match app.store.watches().await {
        Ok(watches) => watches,
        Err(error) => return internal_error(error, theme),
    };
    Owner::new().with(|| {
        let options = CounterOptions { grouping: Some(','), ..Default::default() };
        let watch_count = watches.len() as f64;
        let entries = if watches.is_empty() {
            view! { <EmptyState title="No watches yet" /> }.into_any()
        } else {
            let cards = watches.into_iter().map(|watch| {
                let name = watch_name(&watch);
                let kind = watch_kind(Source::parse(&watch.url).ok().as_ref());
                view! {
                    <li>
                        <Link href=format!("/watches/{}", watch.id) class="library-watch-card">
                            <span class="library-watch-cover" data-kind=kind>
                                {watch.artwork.map(|url| view! {
                                    <img src=url alt="" width="240" height="240" loading="lazy" referrerpolicy="no-referrer" />
                                })}
                            </span>
                            <span class="library-watch-name" title=name>{name.clone()}</span>
                            <span class="library-watch-kind">{kind}</span>
                        </Link>
                    </li>
                }
            }).collect_view();
            view! { <ul class="library-watch-grid" role="list">{cards}</ul> }.into_any()
        };
        page(theme, "Library", "library", view! {
            <main class="app-main">
                <header class="page-heading"><h1>"Library"</h1></header>
                <dl class="library-stats" aria-label="Library totals" aria-busy="true" data-library-stats="">
                    <div><dt>"Songs"</dt><dd data-library-count="songs">"—"</dd></div>
                    <div><dt>"Albums"</dt><dd data-library-count="albums">"—"</dd></div>
                    <div><dt>"Artists"</dt><dd data-library-count="artists">"—"</dd></div>
                    <div><dt>"Watches"</dt><dd><Counter value=watch_count options=options.clone() /></dd></div>
                </dl>
                <template data-library-counter=""><Counter value=0.0 options=options /></template>
                <p class="doctor-muted" data-library-note="" role="status" hidden=true></p>
                <RunList />
                <Section title="Your watches" class="library-watches" flush=true>
                    {entries}
                    <Link href="/watches".to_owned() class="library-watchlist-link">"Open Watchlist"</Link>
                </Section>
            </main>
        }).into_response()
    })
}

pub(super) async fn overview(State(app): State<App>) -> Response {
    match Doctor::overview(app.music_root).await {
        Ok(totals) => ([(header::CACHE_CONTROL, "no-store")], Json(totals)).into_response(),
        Err(error) => {
            eprintln!("Read library overview: {error:#}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not read your music directory",
            )
                .into_response()
        }
    }
}
