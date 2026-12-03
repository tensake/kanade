use aikyatchi::{Button, ButtonVariant, Counter, CounterOptions, EmptyState, Link, Section};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use leptos::prelude::*;

use crate::catalog::source::Source;

use super::usage::{self, UsageQuery};
use super::{App, NavPage, doctor::RunList, internal_error, page, theme, watch_kind, watch_name};

pub(super) async fn page_view(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<UsageQuery>,
) -> Response {
    let theme = theme(&headers);
    let (watches, inventory) = tokio::join!(app.store.watches(), app.usage.snapshot());
    let watches = match watches {
        Ok(watches) => watches,
        Err(error) => return internal_error(error, theme),
    };
    let inventory = inventory
        .inspect_err(|error| eprintln!("Read library overview: {error:#}"))
        .ok();
    let totals = inventory.as_ref().map(|inventory| &inventory.overview);
    let days = query.days();
    let history = if let Some(inventory) = &inventory {
        inventory
            .history(&app.store, days)
            .await
            .inspect_err(|error| eprintln!("Read library storage history: {error:#}"))
            .ok()
    } else {
        None
    };
    let note = match totals {
        None => "Could not load library totals. Reload the page to retry.".into(),
        Some(totals) if totals.unreadable > 0 => {
            format!("{} files or folders could not be read.", totals.unreadable)
        }
        Some(_) => String::new(),
    };
    let hide_note = note.is_empty();
    Owner::new().with(|| {
        let options = CounterOptions { grouping: Some(','), ..Default::default() };
        let counts = [
            ("Songs", "songs", totals.map(|totals| totals.songs as f64)),
            ("Albums", "albums", totals.map(|totals| totals.albums as f64)),
            ("Artists", "artists", totals.map(|totals| totals.artists as f64)),
            ("Watches", "watches", Some(watches.len() as f64)),
        ].into_iter().map(|(label, key, count)| {
            let options = options.clone();
            view! {
                <div>
                    <dt>{label}</dt>
                    <dd data-library-count=(key != "watches").then_some(key)>
                        <Counter value=count.unwrap_or(f64::NAN) options />
                    </dd>
                </div>
            }
        }).collect_view();
        let entries = if watches.is_empty() {
            view! { <EmptyState title="No watches yet" /> }.into_any()
        } else {
            let cards = watches.iter().map(|watch| {
                let name = watch_name(watch);
                let kind = watch_kind(Source::parse(&watch.url).ok().as_ref());
                let href = format!("/watches/{}", watch.id);
                let artwork = watch.artwork.clone();
                view! {
                    <li>
                        <Link href=href class="library-watch-card">
                            <span class="library-watch-cover" data-kind=kind>
                                {artwork.map(|url| view! {
                                    <img src=url alt="" width="240" height="240" loading="lazy" referrerpolicy="no-referrer" />
                                })}
                            </span>
                            <span class="library-watch-name" title=name>{name.clone()}</span>
                            <span class="library-watch-kind">{kind}</span>
                        </Link>
                    </li>
                }
            }).collect_view();
            view! { <ul id="library-watch-grid" class="library-watch-grid" role="list">{cards}</ul> }.into_any()
        };
        page(theme, "Library", NavPage::Library, Some(&watches), view! {
            <main class="app-main">
                <header class="page-heading">
                    <h1>"Library"</h1>
                </header>
                <dl class="library-stats" aria-label="Library totals" data-library-stats=""
                    data-overview-failed=totals.is_none().then_some("")>
                    {counts}
                </dl>
                <p class="doctor-muted" data-library-note="" role="status" hidden=hide_note>{note}</p>
                <RunList />
                <Section title="Your watches" class="library-watches" flush=true>
                    {entries}
                    <div class="library-watch-actions">
                        <span data-library-watch-more="" hidden=true>
                            <Button variant=ButtonVariant::Outline attr:aria-controls="library-watch-grid">
                                "Show more"
                            </Button>
                        </span>
                        <Link href="/watches".to_owned()>"Open Watchlist"</Link>
                    </div>
                </Section>
                {usage::panel(inventory.as_deref(), days, history)}
            </main>
        }).into_response()
    })
}

pub(super) async fn overview(State(app): State<App>) -> Response {
    match app.usage.snapshot().await {
        Ok(inventory) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(&inventory.overview),
        )
            .into_response(),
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
