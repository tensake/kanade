use aikyatchi::{Link, NavItem, NavList, NavMotion};
use axum::{
    extract::State,
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use leptos::prelude::*;

use super::progress::TaskProgress;
use super::{ACCOUNT, App, DOCTOR, Source, Store, Watch, icon, watch_kind, watch_name};

const MENU: &str = "M4 6h16M4 12h16M4 18h16";
const LIBRARY: &str = "M4 5h4v14H4zM8 5h4v14H8zM14 6l4-1 4 13-4 1z";
const WATCHLIST: &str =
    "M3 12s3.3-6 9-6 9 6 9 6-3.3 6-9 6-9-6-9-6Zm11.5 0a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0Z";
pub(super) const SETTINGS: &str =
    "M4 7h5m4 0h7M4 12h10m4 0h2M4 17h2m4 0h10M9 5h4v4H9zM14 10h4v4h-4zM6 15h4v4H6z";
const COVER: &str = "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18Zm0 7a2 2 0 1 0 0 4 2 2 0 0 0 0-4Z";
const DOWNLOAD: &str = "M12 3v12m-5-5 5 5 5-5M4 16v5h16v-5";
const SIDEBAR_WATCH_LIMIT: usize = 6;

#[derive(Clone, Copy)]
pub(super) enum NavPage {
    Library,
    Discover,
    Watchlist,
    Watch(i64),
    Doctor,
    DirectDownload,
    Settings,
}

pub(super) async fn sidebar_watches(store: &Store) -> Option<Vec<Watch>> {
    store
        .watches()
        .await
        .inspect_err(|error| eprintln!("Load sidebar watches: {error:#}"))
        .ok()
}

pub(super) fn render(page: NavPage, watches: Option<&[Watch]>) -> impl IntoView + 'static {
    let items = vec![
        NavItem::new("library", "Library", "/").with_icon(|| icon(LIBRARY).run()),
        NavItem::new("watches", "Watchlist", "/watches").with_icon(|| icon(WATCHLIST).run()),
        NavItem::new("discover", "Discover", "/discover").with_icon(|| icon(COVER).run()),
        NavItem::new("doctor", "Doctor", "/doctor").with_icon(|| icon(DOCTOR).run()),
        NavItem::new("direct-download", "Direct Download", "/direct-download")
            .with_icon(|| icon(DOWNLOAD).run()),
        NavItem::new("settings", "Settings", "/settings").with_icon(|| icon(SETTINGS).run()),
    ];
    let current = match page {
        NavPage::Discover => "discover",
        NavPage::Library => "library",
        NavPage::Watchlist | NavPage::Watch(_) => "watches",
        NavPage::Doctor => "doctor",
        NavPage::DirectDownload => "direct-download",
        NavPage::Settings => "settings",
    };
    let active_watch = match page {
        NavPage::Watch(id) => Some(id),
        _ => None,
    };
    let username = super::auth::username();
    view! {
        <header class="app-sidebar" data-app-sidebar="">
            <div class="app-sidebar-brand">
                <button class="app-sidebar-toggle" type="button" aria-label="Toggle sidebar"
                    aria-expanded="true" aria-controls="app-sidebar-watches" title="Toggle sidebar"
                    data-sidebar-toggle="">{icon(MENU).run()}</button>
                <Link href="/".to_owned() class="app-name">
                    <img src="/assets/kanade.svg" alt="" width="36" height="36" />
                    <span>"kanade"</span>
                </Link>
            </div>
            <div>
                <NavList items=items current=current.to_owned() label="Primary navigation" class="app-nav" />
            </div>
            <div class="app-sidebar-watch-panel" id="app-sidebar-watches">
                {watch_navigation(active_watch, watches)}
            </div>
            <div class="app-sidebar-footer">
                <TaskActivity />
                <small class="app-version">{concat!("v", env!("CARGO_PKG_VERSION"))}</small>
                {username.map(|name| view! {
                    <Link href="/settings/account".to_owned() class="app-account">
                        <span class="app-account-icon">{icon(ACCOUNT).run()}</span>
                        <span class="app-account-name">{name}</span>
                    </Link>
                })}
            </div>
        </header>
    }
}

pub(super) async fn watches_fragment(State(app): State<App>) -> Response {
    let Some(watches) = sidebar_watches(&app.store).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let html = Owner::new().with(|| watch_navigation(None, Some(&watches)).to_html());
    ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response()
}

fn watch_navigation(active_watch: Option<i64>, watches: Option<&[Watch]>) -> impl IntoView + use<> {
    let motion = NavMotion::default();
    let nav_style = format!(
        "--ak-nav-enter:{}ms;--ak-nav-duration:{}ms",
        motion.entry_ms, motion.transition_ms
    );
    let mut recent: Vec<_> = watches.unwrap_or_default().iter().collect();
    recent.sort_unstable_by_key(|watch| std::cmp::Reverse((watch.last_played, watch.id)));
    let entries = recent.into_iter().take(SIDEBAR_WATCH_LIMIT).map(|watch| {
        let id = watch.id;
        let name = watch_name(watch);
        let title = name.clone();
        let kind = watch_kind(Source::parse(&watch.url).ok().as_ref());
        view! {
            <li>
                <a href=format!("/watches/{id}") title=title data-ak-nav-item="" draggable="false"
                    aria-current=(active_watch == Some(id)).then_some("page")>
                    <span class="app-watch-cover" aria-hidden="true">
                        {icon(COVER).run()}
                        {watch.artwork.clone().map(|url| view! {
                            <img src=url alt="" width="36" height="36" loading="lazy" referrerpolicy="no-referrer" />
                        })}
                    </span>
                    <span class="app-watch-meta">
                        <strong>{name}</strong>
                        <span>{kind}</span>
                    </span>
                </a>
            </li>
        }
    }).collect_view();
    view! {
        <nav class="app-sidebar-watches" aria-labelledby="app-watches-heading"
            data-app-watches="" data-watches-loaded=watches.is_some().then_some("")>
            <h2 id="app-watches-heading">"Your watches"</h2>
            {match watches {
                Some([]) => view! { <p>"No watches yet"</p> }.into_any(),
                None => view! { <p>"Watches are unavailable"</p> }.into_any(),
                // Use Aikyatchi's pill markup to keep per-watch artwork and metadata.
                Some(_) => view! {
                    <div class="ak-nav app-watch-nav" data-ak-nav="pill" data-follow-hover="true" style=nav_style>
                        <ul role="list">{entries}</ul>
                    </div>
                }.into_any(),
            }}
        </nav>
    }
}

#[component]
pub(super) fn TaskActivity(#[prop(optional)] scope: Option<&'static str>) -> impl IntoView {
    let (class, heading, id) = match scope {
        Some("download") => ("page-tasks", "Downloads", "download-activity"),
        Some(_) => ("page-tasks", "Watch activity", "watch-activity"),
        None => ("sidebar-tasks", "Tasks", "sidebar-tasks-heading"),
    };
    view! {
        <section class=class data-task-list=scope.unwrap_or("sidebar") aria-labelledby=id hidden=scope != Some("download")>
            <h2 id=id tabindex=(scope == Some("download")).then_some("-1")>{heading}</h2>
            <p class="doctor-muted" data-tasks-empty="" hidden=true>"No direct downloads yet."</p>
            <ul class="sidebar-task-list" role="list"></ul>
            <template>
                <li class="sidebar-task">
                    <a href="/doctor" class="sidebar-task-link">
                        <span class="sidebar-task-title" data-task-title=""></span>
                        <span class="sidebar-task-status" data-task-status=""></span>
                    </a>
                    <TaskProgress compact=scope.is_none() />
                    <p class="sidebar-task-detail" data-task-detail="" hidden=true></p>
                    <form method="post" data-task-cancel="" hidden=true>
                        <button class="ak-button" type="submit">"Cancel"</button>
                    </form>
                </li>
            </template>
        </section>
    }
}
