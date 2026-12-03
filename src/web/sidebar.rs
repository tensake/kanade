use aikyatchi::{Link, NavItem, NavList, NavMotion};
use leptos::prelude::*;

use super::{DOCTOR, Source, Store, Watch, icon, watch_kind, watch_name};

const MENU: &str = "M4 6h16M4 12h16M4 18h16";
const LIBRARY: &str = "M4 5h4v14H4zM8 5h4v14H8zM14 6l4-1 4 13-4 1z";
const WATCHLIST: &str =
    "M3 12s3.3-6 9-6 9 6 9 6-3.3 6-9 6-9-6-9-6Zm11.5 0a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0Z";
const SETTINGS: &str =
    "M4 7h5m4 0h7M4 12h10m4 0h2M4 17h2m4 0h10M9 5h4v4H9zM14 10h4v4h-4zM6 15h4v4H6z";
const COVER: &str = "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18Zm0 7a2 2 0 1 0 0 4 2 2 0 0 0 0-4Z";

#[derive(Clone, Copy)]
pub(super) enum NavPage {
    Library,
    Watchlist,
    Watch(i64),
    Doctor,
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
        NavItem::new("doctor", "Doctor", "/doctor").with_icon(|| icon(DOCTOR).run()),
        NavItem::new("settings", "Settings", "/settings").with_icon(|| icon(SETTINGS).run()),
    ];
    let current = match page {
        NavPage::Library => "library",
        NavPage::Watchlist | NavPage::Watch(_) => "watches",
        NavPage::Doctor => "doctor",
        NavPage::Settings => "settings",
    };
    let active_watch = match page {
        NavPage::Watch(id) => Some(id),
        _ => None,
    };
    let motion = NavMotion::default();
    let nav_style = format!(
        "--ak-nav-enter:{}ms;--ak-nav-duration:{}ms",
        motion.entry_ms, motion.transition_ms
    );
    let entries = watches.unwrap_or_default().iter().map(|watch| {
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
        <header class="app-sidebar" data-app-sidebar="">
            <div class="app-sidebar-brand">
                <button class="app-sidebar-toggle" type="button" aria-label="Toggle sidebar"
                    aria-expanded="true" aria-controls="app-sidebar-watches" title="Toggle sidebar"
                    data-sidebar-toggle="" hidden=true>{icon(MENU).run()}</button>
                <Link href="/".to_owned() class="app-name">
                    <img src="/assets/librarian.svg" alt="" width="36" height="36" />
                    <span>"Librarian"</span>
                </Link>
            </div>
            <div>
                <NavList items=items current=current.to_owned() label="Primary navigation" class="app-nav" />
            </div>
            <div class="app-sidebar-watch-panel" id="app-sidebar-watches">
                <nav class="app-sidebar-watches" aria-labelledby="app-watches-heading"
                    data-app-watches="" data-watches-loaded=watches.is_some().then_some("")>
                    <h2 id="app-watches-heading">"Your watches"</h2>
                    {match watches {
                        Some([]) => view! { <p>"No watches yet"</p> }.into_any(),
                        None => view! { <p>"Watches are unavailable"</p> }.into_any(),
                        // NavItem icons are function pointers. Use Aikyatchi's pill markup to keep per-watch artwork and metadata.
                        Some(_) => view! {
                            <div class="ak-nav app-watch-nav" data-ak-nav="pill" data-follow-hover="true" style=nav_style>
                                <ul role="list">{entries}</ul>
                            </div>
                        }.into_any(),
                    }}
                </nav>
            </div>
            <small class="app-version">{concat!("v", env!("CARGO_PKG_VERSION"))}</small>
        </header>
    }
}
