use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use crate::catalog::{ArtistMetrics, Catalog};
use crate::store::{AUTOMATIC_DOWNLOADING, AUTOMATIC_QUEUED, WatchTrack};
use crate::worker::playback::{audio_url, mime};
use aikyatchi::{Carousel, CarouselOptions, Counter, CounterOptions};

use super::*;

#[derive(Serialize)]
struct TrackStatus {
    id: i64,
    label: &'static str,
    tone: &'static str,
    downloadable: bool,
    error: Option<String>,
    catalog: String,
    playback: Option<String>,
    mime: Option<&'static str>,
}

impl TrackStatus {
    fn new(track: &WatchTrack, root: &std::path::Path) -> (Self, Tone) {
        let installed = track.installed();
        let path = track.path.as_deref().filter(|_| installed);
        let (label, tone, name) = match (track.job, installed, track.available, track.previous) {
            (2 | AUTOMATIC_DOWNLOADING, _, _, _) => ("Downloading", Tone::Info, "info"),
            (1 | AUTOMATIC_QUEUED, _, _, _) => ("Queued", Tone::Info, "info"),
            (_, true, _, _) => ("Installed", Tone::Success, "success"),
            (_, _, _, _) if track.error.as_deref() == Some("No match found") => {
                ("No match found", Tone::Neutral, "neutral")
            }
            (_, _, false, _) if track.video.as_deref() == Some("") => {
                ("No match found", Tone::Neutral, "neutral")
            }
            (_, _, false, _) => ("Unavailable", Tone::Neutral, "neutral"),
            (_, _, _, true) => ("Missing", Tone::Warning, "warning"),
            _ => ("Not installed", Tone::Neutral, "neutral"),
        };
        let mut catalog = DefaultHasher::new();
        (
            &track.title,
            &track.album,
            &track.release_id,
            &track.release_kind,
            track.release_year,
            track.top_rank,
            &track.artist,
            track.duration,
            &track.thumbnail,
            &track.cover,
        )
            .hash(&mut catalog);
        (
            Self {
                id: track.id,
                label,
                tone: name,
                downloadable: !installed && track.available && track.job == 0,
                error: track.error.clone(),
                catalog: format!("{:016x}", catalog.finish()),
                playback: path.and_then(|path| audio_url(root, path)),
                mime: path.and_then(mime),
            },
            tone,
        )
    }
}

async fn track_statuses(
    store: &Store,
    id: i64,
    root: PathBuf,
) -> anyhow::Result<Vec<(WatchTrack, TrackStatus, Tone)>> {
    let tracks = store.tracks(id, true).await?;
    Ok(tokio::task::spawn_blocking(move || {
        tracks
            .into_iter()
            .map(|track| {
                let (status, tone) = TrackStatus::new(&track, &root);
                (track, status, tone)
            })
            .collect()
    })
    .await?)
}

pub(super) async fn detail(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    let watch = match app.store.watch(id).await {
        Ok(Some(watch)) => watch,
        Ok(None) => return message(StatusCode::NOT_FOUND, theme, "This watch no longer exists."),
        Err(error) => return internal_error(error, theme),
    };
    let source = Source::parse(&watch.url).ok();
    let secondary = crate::catalog::secondary::Link::parse(&watch.url);
    let artist = matches!(source, Some(Source::Artist(_) | Source::Handle(_)))
        || secondary.as_ref().is_some_and(|link| link.artist());
    let (tracks, watches, metrics, catalog) = tokio::join!(
        track_statuses(&app.store, id, app.music_root.clone()),
        sidebar_watches(&app.store),
        async {
            if artist && let Some(source) = &source {
                cached_metrics(&app.store, source.url()).await
            } else {
                None
            }
        },
        super::navidrome::page_catalog(&app, &headers),
    );
    let tracks = match tracks {
        Ok(tracks) => tracks,
        Err(error) => return internal_error(error, theme),
    };
    let annotations = match_annotations(&app, &catalog, &tracks).await;
    Owner::new().with(|| {
        let name = watch_name(&watch);
        let edit_name = name.clone();
        let source_link = source.as_ref().map(Source::url).or_else(|| secondary.as_ref().map(|link| link.url()));
        let title = match source_link {
            Some(url) => view! { <Link href=url class="watch-hero-title">{name}</Link> }.into_any(),
            None => name.into_any(),
        };
        let metrics_url = (artist && source.is_some() && !tracks.is_empty() && metrics.is_none()).then(|| format!("/watches/{id}/artist-metrics"));
        let kind = if artist { "Artist" } else { "Album" };
        let artwork = watch.artwork.clone().or_else(|| tracks.iter().find_map(|(track, _, _)| track.cover.clone()))
            .or_else(|| (!artist).then(|| tracks.iter().find_map(|(track, _, _)| track.video.as_deref().and_then(player::video_thumbnail))).flatten());
        let empty = tracks.is_empty();
        let can_download = tracks.iter().any(|(_, status, _)| status.downloadable);
        let catalog = if empty {
            view! {
                <Section title="Songs" flush=true>
                    <EmptyState title="No tracks yet" description="Tracks will appear after kanade scans this watch." />
                </Section>
            }.into_any()
        } else if artist {
            artist_catalog(id, &tracks, &annotations).into_any()
        } else {
            let rows = track_rows(id, &tracks, TrackListKind::Release, &annotations);
            songs_section(rows).into_any()
        };
        let metadata = artist.then(|| view! {
            <div class="watch-metrics-slot" data-artist-metrics=metrics_url>{metrics.map(metrics_view)}</div>
        });
        let actions = view! {
                            {if empty && (watch.preview || (artist && watch.source_name.is_none())) {
                                let busy = watch.phase == "running" || watch.status == "Fetch queued";
                                let status = if busy || watch.preview { watch.status.clone() } else { String::new() };
                                fetch_action(format!("/watches/{id}/fetch"), "Fetch information", busy, status, ButtonVariant::Primary).into_any()
                            } else {
                                view! {<form method="get" action="/doctor">
                                    <input type="hidden" name="scope" value=id.to_string() />
                                    <Button kind=ButtonType::Submit icon=icon(DOCTOR)>"Run Doctor"</Button>
                                </form>}.into_any()
                            }}
                            <form method="post" hidden=empty action=format!("/watches/{id}/tracks/download")>
                                <Button kind=ButtonType::Submit disabled=!can_download class="watch-download-all"
                                    icon=icon(DOWNLOAD)>"Download All"</Button>
                            </form>
                            {if watch.preview && !empty {
                                let pending = watch.phase == "running" || watch.status == "Fetch queued";
                                view! {
                                {fetch_action(format!("/watches/{id}/fetch"), "Refresh information", pending, watch.status.clone(), ButtonVariant::Outline)}
                                <form method="post" action="/add">
                                    <input type="hidden" name="url" value=watch.url.clone() />
                                    <input type="hidden" name="label" value=edit_name />
                                    <input type="hidden" name="enabled" value="on" />
                                    <input type="hidden" name="new_only" value="on" />
                                    <Button kind=ButtonType::Submit>"Watch"</Button>
                                </form>}.into_any()
                            } else if !watch.preview {
                                view! {<EditTrigger id=id name=edit_name detail=true />}.into_any()
                            } else { ().into_any() }}
        };
        page(theme, "Watch details", NavPage::Watch(id), watches.as_deref(), view! {
            <main class="app-main watch-detail">
                {catalog_hero(title, kind, artwork, metadata, actions)}
                {(!watch.preview).then(|| view! {<EditDialog watch=watch detail=true />})}
                <div class="watch-catalog" data-track-list=format!("/watches/{id}/tracks")>
                    <sidebar::TaskActivity scope="watcher" />
                    {catalog}
                </div>
            </main>
        }).into_response()
    })
}

pub(super) fn songs_section(rows: impl IntoView + 'static) -> impl IntoView {
    view! { <Section title="Songs" flush=true>{rows}</Section> }
}

pub(super) fn fetch_button(action: String, busy: Option<String>) -> impl IntoView {
    fetch_action(
        action,
        "Fetch information",
        busy.is_some(),
        busy.unwrap_or_default(),
        ButtonVariant::Primary,
    )
}

fn fetch_action(
    action: String,
    label: &'static str,
    pending: bool,
    status: String,
    variant: ButtonVariant,
) -> impl IntoView {
    view! {
        <form method="post" action=action data-rec-pending=pending.then_some("")>
            <Button variant=variant kind=ButtonType::Submit disabled=pending>{label}</Button>
            {(!status.is_empty()).then(|| view! {<span role="status">{status}</span>})}
        </form>
    }
}

pub(super) async fn fetch_preview(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    if !same_site(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let result: anyhow::Result<_> = async {
        let Some(watch) = app.store.watch(id).await? else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        if watch.preview {
            app.store
                .fetch_preview(watch.url, watch.label, watch.artwork)
                .await?;
        } else {
            app.store.rescan(id).await?;
        }
        app.wake.notify_one();
        Ok(Redirect::to(&format!("/watches/{id}")).into_response())
    }
    .await;
    result.unwrap_or_else(|error| internal_error(error, theme(&headers)))
}

pub(super) fn collection_detail(
    title: String,
    kind: &'static str,
    artwork: Option<String>,
    actions: impl IntoView + 'static,
    contents: impl IntoView + 'static,
) -> impl IntoView {
    view! {
        <main class="app-main watch-detail">
            {catalog_hero(title, kind, artwork, (), actions)}
            <div class="watch-catalog">{contents}</div>
        </main>
    }
}

fn catalog_hero(
    title: impl IntoView + 'static,
    kind: &'static str,
    artwork: Option<String>,
    metadata: impl IntoView + 'static,
    actions: impl IntoView + 'static,
) -> impl IntoView {
    view! {
        <header class="watch-hero" data-kind=kind>
            {artwork.map(|url| view! {
                <img class="watch-hero-image" data-song-artwork="" src=url alt="" width="1200" height="600"
                    fetchpriority="high" referrerpolicy="no-referrer" />
            })}
            <div class="watch-hero-content">
                <h1>{title}</h1>
                {metadata}
                <div class="watch-hero-actions">{actions}</div>
            </div>
        </header>
    }
}

async fn cached_metrics(store: &Store, url: String) -> Option<ArtistMetrics> {
    store
        .artist_metrics(url)
        .await
        .inspect_err(|error| eprintln!("Read artist metrics cache: {error:#}"))
        .ok()
        .flatten()
}

fn metrics_view(metrics: ArtistMetrics) -> impl IntoView {
    let entries = [
        ("monthly audience", metrics.monthly_audience),
        ("subscribers", metrics.subscribers),
    ]
    .into_iter()
    .filter_map(|(label, value)| value.map(|value| (label, value)))
    .map(|(label, value)| {
        view! {
            <div><dt>{label}</dt><dd>{metric_counter(value)}</dd></div>
        }
    })
    .collect_view();
    view! { <dl class="watch-metrics">{entries}</dl> }
}

fn metric_counter(display: String) -> AnyView {
    let suffix = display
        .chars()
        .last()
        .filter(|ch| matches!(ch.to_ascii_uppercase(), 'K' | 'M' | 'B' | 'T'));
    let number = suffix
        .map_or(display.as_str(), |ch| {
            display.strip_suffix(ch).unwrap_or(&display)
        })
        .trim_end();
    let Some(value) = number
        .replace(',', "")
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0 && *value < 1e21)
    else {
        return display.into_any();
    };
    let options = CounterOptions {
        grouping: Some(','),
        decimals: number
            .split_once('.')
            .map_or(0, |(_, fraction)| fraction.len().min(10) as u8),
        suffix: suffix.map_or_else(String::new, |ch| ch.to_string()),
        ..Default::default()
    };
    view! { <Counter value=value options /> }.into_any()
}

pub(super) async fn artist_metrics(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let source = match app.store.watch(id).await {
        Ok(Some(watch)) => Source::parse(&watch.url).ok(),
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            eprintln!("Read artist metrics watch: {error:#}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let Some(source @ (Source::Artist(_) | Source::Handle(_))) = source else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let url = source.url();
    let metrics = if let Some(metrics) = cached_metrics(&app.store, url.clone()).await {
        metrics
    } else {
        let metrics = match Catalog::new() {
            Ok(catalog) => catalog.artist_metrics(source).await,
            Err(error) => return internal_error(error, theme(&headers)),
        };
        if let Err(error) = app.store.cache_artist_metrics(url, metrics.clone()).await {
            eprintln!("Save artist metrics cache: {error:#}");
        }
        metrics
    };
    let response = if headers
        .get(header::ACCEPT)
        .is_some_and(|accept| accept == "text/html")
    {
        Owner::new()
            .with(|| Html(metrics_view(metrics).to_html()))
            .into_response()
    } else {
        Json(metrics).into_response()
    };
    ([(header::CACHE_CONTROL, "private, no-store")], response).into_response()
}

type TrackRow = (WatchTrack, TrackStatus, Tone);

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrackListKind {
    Featured,
    ShortReleases,
    Release,
}

type TrackAnnotations<'a> = HashMap<i64, &'a crate::navidrome::RemoteSong>;

async fn match_annotations<'a>(
    app: &App,
    catalog: &'a crate::navidrome::Catalog,
    tracks: &[TrackRow],
) -> TrackAnnotations<'a> {
    if catalog.is_empty() {
        return HashMap::new();
    }
    let needs_tags = tracks.iter().any(|(_, status, _)| {
        status
            .playback
            .as_deref()
            .is_some_and(|url| catalog.song_for_audio_url(url).is_none())
    });
    let inventory = if needs_tags {
        app.usage
            .snapshot()
            .await
            .inspect_err(|error| eprintln!("Read library song tags: {error:#}"))
            .ok()
    } else {
        None
    };
    let by_url: HashMap<_, _> = inventory
        .iter()
        .flat_map(|inventory| inventory.songs.iter())
        .map(|song| (song.url.as_str(), song))
        .collect();
    tracks
        .iter()
        .filter_map(|(track, status, _)| {
            let matched = status
                .playback
                .as_deref()
                .and_then(|url| {
                    catalog.song_for_audio_url(url).or_else(|| {
                        let song = by_url.get(url)?;
                        catalog.song_for_tags(&song.title, &song.artist, &song.album)
                    })
                })
                .or_else(|| {
                    catalog.song_for_tags(&track.title, track.artist.as_deref()?, &track.album)
                })?;
            Some((track.id, matched))
        })
        .collect()
}

fn track_rows<'a>(
    id: i64,
    tracks: impl IntoIterator<Item = &'a TrackRow>,
    kind: TrackListKind,
    annotations: &TrackAnnotations<'_>,
) -> AnyView {
    let show_release = kind != TrackListKind::Release;
    let rows = tracks.into_iter().map(|(track, status, tone)| {
            let track_id = track.id;
            let anchor = (kind == TrackListKind::ShortReleases).then(|| format!("track-{track_id}"));
            let catalog = status.catalog.clone();
            let title = track.title.clone();
            let play_title = title.clone();
            let accessible_label = format!("Download {title}");
            let error = status.error.clone();
            let has_error = error.is_some();
            let tone = *tone;
            let label = status.label;
            let downloadable = status.downloadable;
            let editor = super::navidrome::song_annotations(
                status.playback.as_deref(), annotations.get(&track_id).copied(),
            );
            let duration = track.duration.map(|seconds| format!("{}:{:02}", seconds / 60, seconds % 60));
            view! {
                <li class="track-row" data-song-entry="" id=anchor tabindex=(kind == TrackListKind::ShortReleases).then_some("-1") data-track-id=track_id.to_string() data-track-catalog=catalog>
                    <player::TrackCover title=play_title artist=track.artist.clone().unwrap_or_default()
                        album=track.album.clone()
                        url=status.playback.clone() mime=status.mime thumbnail=track.thumbnail.clone()
                        video_artwork=track.video.as_deref().and_then(player::video_thumbnail) />
                    <span class="track-title" title=title.clone()>{title.clone()}</span>
                    <span class="track-artist" title=track.artist.clone()>{track.artist.clone()}</span>
                    {show_release.then(|| view! { <span class="track-album" title=track.album.clone()>{track.album.clone()}</span> })}
                    <span class="track-duration">{duration}</span>
                    <span class="track-status" aria-live="polite"><Badge tone=tone>{label}</Badge></span>
                    {editor}
                    <form class="track-download" method="post"
                        action=format!("/watches/{id}/tracks/{track_id}/download") hidden=!downloadable>
                        <Button kind=ButtonType::Submit variant=ButtonVariant::Outline icon=icon(DOWNLOAD)
                            accessible_label=accessible_label><span>"Download"</span></Button>
                    </form>
                    <div class="track-error" hidden=!has_error><Notice tone=Tone::Danger>{error}</Notice></div>
                </li>
            }
    }).collect_view();
    view! {
        <ul class="track-rows" data-player-queue="" data-kind=if show_release { "Artist" } else { "Album" }
            data-short-releases=(kind == TrackListKind::ShortReleases).then_some("") role="list">{rows}</ul>
    }.into_any()
}

struct ReleaseGroup<'a> {
    tracks: Vec<&'a TrackRow>,
}

impl ReleaseGroup<'_> {
    fn first(&self) -> &WatchTrack {
        &self.tracks[0].0
    }

    fn anchor(&self) -> String {
        format!("release-{}", self.first().id)
    }

    fn kind(&self) -> &str {
        let track = self.first();
        track.release_kind.as_deref().unwrap_or_else(|| {
            // Older catalogs have no release metadata. Match both plain and bilingual titles.
            let title = track.title.trim().to_lowercase();
            let album = track.album.trim().to_lowercase();
            if track.release_id.is_none()
                && self.tracks.len() == 1
                && !album.is_empty()
                && (title == album
                    || title
                        .strip_suffix(&album)
                        .is_some_and(|prefix| prefix.ends_with(" - ")))
            {
                "Single"
            } else {
                "Album"
            }
        })
    }

    fn metadata(&self) -> String {
        self.first().release_year.map_or_else(
            || self.kind().to_owned(),
            |year| format!("{} · {year}", self.kind()),
        )
    }
}

fn release_tracks(
    id: i64,
    release: &ReleaseGroup<'_>,
    show_type: bool,
    annotations: &TrackAnnotations<'_>,
) -> impl IntoView + use<> {
    view! {
        <section class="release-tracks" id=release.anchor()>
            <h3>{release.first().album.clone()}</h3>
            {show_type.then(|| view! { <p class="release-type">{release.metadata()}</p> })}
            {track_rows(id, release.tracks.iter().copied(), TrackListKind::Release, annotations)}
        </section>
    }
}

fn artist_catalog(
    id: i64,
    tracks: &[TrackRow],
    annotations: &TrackAnnotations<'_>,
) -> impl IntoView + use<> {
    let mut featured: Vec<_> = tracks
        .iter()
        .filter(|(track, _, _)| track.top_rank.is_some())
        .collect();
    let heading = if featured.is_empty() {
        featured = tracks.iter().collect();
        featured.sort_unstable_by_key(|(track, _, _)| std::cmp::Reverse(track.id));
        "New songs"
    } else {
        featured.sort_unstable_by_key(|(track, _, _)| (track.top_rank, track.id));
        featured.dedup_by_key(|(track, _, _)| track.top_rank);
        "Top songs"
    };
    featured.truncate(5);

    let mut indices = std::collections::HashMap::new();
    let mut releases: Vec<ReleaseGroup<'_>> = Vec::new();
    for row in tracks {
        let track = &row.0;
        let key = (track.release_id.as_deref(), track.album.as_str());
        let index = *indices.entry(key).or_insert_with(|| {
            releases.push(ReleaseGroup { tracks: Vec::new() });
            releases.len() - 1
        });
        releases[index].tracks.push(row);
    }

    let (mut short, remaining): (Vec<_>, Vec<_>) = releases.into_iter().partition(|release| {
        ["single", "ep", "single & ep", "singles & eps"]
            .iter()
            .any(|kind| release.kind().eq_ignore_ascii_case(kind))
    });
    short.sort_by_key(|release| std::cmp::Reverse(release.first().release_year));
    let (albums, other): (Vec<_>, Vec<_>) = remaining
        .into_iter()
        .partition(|release| release.kind().eq_ignore_ascii_case("album"));
    let cards: Vec<_> = short.iter().map(|release| {
        let first = release.first();
        let artwork = first.cover.clone().or_else(|| first.thumbnail.clone());
        let track_ids = release.tracks.iter().map(|(track, _, _)| track.id.to_string()).collect::<Vec<_>>().join(" ");
        let playable = release.tracks.iter().copied().find(|(_, status, _)| status.playback.is_some());
        let title = playable.map(|(track, _, _)| track.title.clone());
        let artist = playable.and_then(|(track, _, _)| track.artist.clone());
        let playback = playable.and_then(|(_, status, _)| status.playback.clone());
        let mime = playable.and_then(|(_, status, _)| status.mime);
        let fallback = playback.as_deref().and_then(crate::worker::playback::artwork_url);
        let local_artwork = artwork.is_none().then_some("");
        let artwork_fallback = artwork.as_ref().and(fallback.clone());
        let artwork = artwork.or(fallback).or_else(|| first.video.as_deref().and_then(player::video_thumbnail));
        view! {
                <a class="release-card" href=playback data-release-track-ids=track_ids
                    data-play-track="" data-title=title.clone() data-artist=artist data-album=first.album.clone()
                    data-mime=mime aria-label=title.map(|name| format!("Play {name}"))
                    aria-disabled=playable.is_none().then_some("true")>
                    <span class="track-thumbnail">
                        {artwork.map(|url| view! {
                            <img data-song-artwork="" data-artwork-fallback=artwork_fallback data-video-artwork=first.video.as_deref().and_then(player::video_thumbnail)
                                data-local-artwork=local_artwork src=url alt="" width="192" height="192"
                                loading="lazy" referrerpolicy="no-referrer" />
                        })}
                        <span class="release-card-play" aria-hidden="true">{icon(player::PLAY).run()}</span>
                    </span>
                    <strong>{first.album.clone()}</strong>
                    <span class="release-type">{release.metadata()}</span>
                </a>
        }.into_any()
    }).collect();
    let short_tracks = track_rows(
        id,
        short
            .iter()
            .flat_map(|release| release.tracks.iter().copied()),
        TrackListKind::ShortReleases,
        annotations,
    );
    let album_tracks = albums
        .iter()
        .map(|release| release_tracks(id, release, false, annotations))
        .collect_view();
    let other_tracks = other
        .iter()
        .map(|release| release_tracks(id, release, true, annotations))
        .collect_view();
    let featured_rows = track_rows(id, featured, TrackListKind::Featured, annotations);
    view! {
        <Section title=heading flush=true>{featured_rows}</Section>
        {(!short.is_empty()).then(|| view! {
            <Section flush=true>
                <div class="release-shelf" data-player-queue="">
                    <header class="ak-section-header"><h2>"Singles & EPs"</h2></header>
                    <Carousel label="Singles and EPs"
                        options=CarouselOptions {
                            min_item_width: "8.5rem".into(),
                            previous_label: "Previous releases".into(),
                            next_label: "Next releases".into(),
                            status_format: "Release {first} of {total}".into(),
                            ..Default::default()
                        }
                        children=Box::new(move || Fragment::new(cards)) />
                </div>
                {short_tracks}
            </Section>
        })}
        <div data-related-artists=format!("/watches/{id}/related")></div>
        {(!albums.is_empty()).then(|| view! {
            <Section title="Albums" flush=true><div class="release-groups">{album_tracks}</div></Section>
        })}
        {(!other.is_empty()).then(|| view! {
            <Section title="Other releases" flush=true><div class="release-groups">{other_tracks}</div></Section>
        })}
    }
}

pub(super) async fn download_all(
    State(app): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    if !same_site(&headers) {
        return message(
            StatusCode::FORBIDDEN,
            theme,
            "Submit the download from the watch page.",
        );
    }
    match app.store.queue_watch_tracks(id).await {
        Ok(count) => {
            if count > 0 {
                app.wake.notify_one();
            }
            Redirect::to(&format!("/watches/{id}")).into_response()
        }
        Err(error) => internal_error(error, theme),
    }
}

pub(super) async fn statuses(State(app): State<App>, Path(id): Path<i64>) -> Response {
    match track_statuses(&app.store, id, app.music_root).await {
        Ok(tracks) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(
                tracks
                    .into_iter()
                    .map(|(_, status, _)| status)
                    .collect::<Vec<_>>(),
            ),
        )
            .into_response(),
        Err(error) => {
            eprintln!("Read track status: {error:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub(super) async fn download(
    State(app): State<App>,
    Path((id, track)): Path<(i64, i64)>,
    headers: HeaderMap,
) -> Response {
    let theme = theme(&headers);
    if !same_site(&headers) {
        return message(
            StatusCode::FORBIDDEN,
            theme,
            "Submit the download from the watch page.",
        );
    }
    match app.store.queue_track(id, track).await {
        Ok(true) => {
            app.wake.notify_one();
            Redirect::to(&format!("/watches/{id}")).into_response()
        }
        Ok(false) => message(
            StatusCode::NOT_FOUND,
            theme,
            "This track is unavailable for download.",
        ),
        Err(error) => internal_error(error, theme),
    }
}
