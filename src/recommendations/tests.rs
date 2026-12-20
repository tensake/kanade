use super::*;

#[test]
fn blacklist_is_permanent_and_accepts_additional_artist_names() {
    let mut config: Config = serde_json::from_str(r#"{"artist_blacklist":[]}"#).unwrap();
    assert!(config.artist_blacklisted("  ПОШЛАЯ   МОЛЛИ "));
    assert!(config.artist_blacklisted("Other artist & Пошлая Молли"));
    config.artist_blacklist.insert("Another Band".into());
    assert!(config.artist_blacklisted("another band"));
    assert!(!config.artist_blacklisted("My Other Band"));
}
use crate::store::Store;
use anyhow::Result;

fn apply_events_for_test(pool: &mut Pool, events: Vec<(i64, Song)>, at: i64) {
    apply_events(pool, events.into_iter().map(Ok), at).unwrap();
}
fn song(id: usize) -> Song {
    Song {
        title: format!("Track {id}"),
        artist: format!("Artist {}", id / 6),
        album: "First album".into(),
        duration: 180,
        remote: id.to_string(),
        ..Default::default()
    }
}
fn ranked(k: Kind, p: &Pool, h: &History) -> Playlist {
    generate(
        k,
        p,
        &Taste::build(&p.songs, now()),
        h,
        &Config::default(),
        now(),
    )
}

#[test]
fn recency_and_taste_use_dated_song_events() {
    let at = now();
    let mut p = Pool::default();
    let a = song(0);
    let b = song(6);
    p.insert(a.clone());
    p.insert(b.clone());
    apply_events_for_test(
        &mut p,
        vec![(at - 45 * DAY, a.clone()), (at, b.clone()), (at, b.clone())],
        at,
    );
    let t = Taste::build(&p.songs, at);
    assert!(t.affinity(&b) > t.affinity(&a));
    assert_eq!(p.songs[0].effective, 0.5);
    assert_eq!(p.songs[1].plays, 1);
}
#[test]
fn identity_respects_versions_and_merges_provenance() {
    let mut a = song(0);
    a.sources.insert("Deezer".into());
    let mut b = a.clone();
    b.remote.clear();
    b.title += " - 2020 Remaster";
    b.album = "Deluxe".into();
    b.sources = ["YouTube Music".into()].into();
    let mut p = Pool::default();
    p.insert(a.clone());
    p.insert(b.clone());
    assert_eq!(p.songs.len(), 1);
    assert_eq!(p.songs[0].sources.len(), 2);
    b.title += " (Live)";
    assert!(!a.matches(&b));
    b.title = a.title.clone();
    b.duration += 20;
    assert!(!a.matches(&b));
    a.mbid = "A".into();
    b.mbid = "B".into();
    b.duration = a.duration;
    assert!(!a.matches(&b));
    b.mbid = a.mbid.clone();
    b.title = "Translated title".into();
    assert!(a.matches(&b));
}

#[test]
fn virtual_paths_require_a_unique_match_for_the_installed_recording() {
    let mut file = song(1);
    file.artist = "Band, Guest".into();
    let mut remote = file.clone();
    remote.artist = "Band • Guest".into();
    remote.duration -= 1;
    let mut other = remote.clone();
    other.album = "Another album".into();
    assert_eq!(
        matching::file_match(&file, &[other, remote.clone()]),
        Some(1)
    );
    assert_eq!(
        matching::file_match(&file, &[remote.clone(), remote.clone()]),
        None
    );
    remote.duration -= 1;
    assert_eq!(matching::file_match(&file, &[remote]), None);
}

#[test]
fn missing_scan_results_back_off_and_stop_across_restarts() -> Result<()> {
    let mut s: Song = serde_json::from_str(r#"{"acquisition":"Awaiting library scan"}"#)?;
    let mut at = now();
    for delay in [120, 600] {
        assert!(needs_check(&s, at));
        scan_missed(&mut s, at);
        s = serde_json::from_str(&serde_json::to_string(&s)?)?;
        at += delay;
        assert!(!needs_check(&s, at - 1));
    }
    assert!(needs_check(&s, at));
    scan_missed(&mut s, at);
    assert_eq!(s.acquisition, SCAN_MISSED);
    assert!(!needs_check(&s, at + DAY));
    Ok(())
}
#[test]
fn discovery_excludes_known_listens_and_enforces_diversity() {
    let mut p = Pool::default();
    for id in 0..60 {
        let mut s = song(id);
        if id % 6 == 0 {
            s.plays = 1;
        }
        p.insert(s);
    }
    let mut h = History::default();
    h.recent.insert(song(1));
    h.blocked.insert(song(2));
    h.blocked_artists.insert("artist 2".into());
    let list = ranked(Kind::Weekly, &p, &h);
    let mut counts = HashMap::new();
    for s in list.tracks {
        assert_eq!(s.plays, 0);
        assert!(![song(1).title, song(2).title].contains(&s.title));
        assert_ne!(s.artist, "Artist 2");
        *counts.entry(s.artist).or_insert(0) += 1;
    }
    assert_eq!(counts.len(), 9);
    assert!(counts.values().all(|&n| n <= 3));
}
#[test]
fn rediscovery_uses_actual_listens_and_only_available_files() {
    let at = now();
    let mut p = Pool::default();
    let a = song(0);
    p.insert(a.clone());
    let old = at - 200 * DAY;
    let mut missing = song(6);
    missing.remote.clear();
    missing.local = "/removed".into();
    let mut recent = song(2);
    recent.plays = 2;
    recent.last = at;
    p.insert(recent);
    p.insert(song(3));
    apply_events_for_test(
        &mut p,
        (0..5)
            .map(|i| (old + i, a.clone()))
            .chain([(old, missing)])
            .collect(),
        at,
    );
    let h = History::default();
    let forgotten = ranked(Kind::Forgotten, &p, &h);
    assert_eq!(forgotten.tracks.len(), 1);
    assert_eq!(forgotten.tracks[0].title, a.title);
    let nostalgia = ranked(Kind::Nostalgia, &p, &h);
    assert_eq!(nostalgia.period, month(old));
    assert_eq!(nostalgia.tracks.len(), 1);
    let library = ranked(Kind::Library, &p, &h);
    assert_eq!(library.tracks.len(), 1);
    assert_eq!(library.tracks[0].title, song(3).title);
    assert!(
        ranked(Kind::Nostalgia, &Pool::default(), &h)
            .tracks
            .is_empty()
    );
}
#[test]
fn hidden_gems_require_measured_popularity_and_relevance() {
    let mut p = Pool::default();
    for i in 0..6 {
        let mut s = song(i);
        s.rank = (i != 0).then_some(i as u64);
        p.insert(s);
    }
    let picks = ranked(Kind::Gems, &p, &History::default());
    assert!(!picks.tracks.is_empty());
    assert!(picks.tracks.iter().all(|s| s.rank.is_some_and(|r| r <= 3)));
}
#[tokio::test]
async fn durable_jobs_feedback_history_and_requests_are_isolated() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let a = "local".to_owned();
    let b = "other".to_owned();
    let k = Kind::Weekly;
    assert!(db.rec_claim(a.clone(), k, true).await?);
    assert!(!db.rec_claim(a.clone(), k, true).await?);
    db.rec_recover().await?;
    assert!(db.rec_claim(a.clone(), k, true).await?);
    let mut track = song(0);
    track.remote.clear();
    track.deezer = "11".into();
    track.sources.insert("Deezer".into());
    let list = Playlist {
        tracks: vec![track.clone()],
        ..Default::default()
    };
    db.rec_publish(a.clone(), k, &list, now() + DAY).await?;
    let j = db.rec_job(a.clone(), k).await?;
    assert!(j.generation > 0);
    assert!(!db.rec_claim(a.clone(), k, true).await?);
    db.rec_acquire(a.clone(), j.generation, 0).await?;
    assert_eq!(
        db.rec_job(a.clone(), k).await?.playlist.tracks[0].acquisition,
        "Requested"
    );
    db.rec_acquire(b.clone(), j.generation, 0).await?;
    assert_eq!(db.rec_job(b.clone(), k).await?.generation, 0);
    assert!(
        !db.rec_feedback(b.clone(), j.generation, 0, "song".into())
            .await?
    );
    assert!(
        db.rec_feedback(a.clone(), j.generation, 0, "more".into())
            .await?
    );
    let event = vec![(now() + 1, track.clone())];
    db.rec_append(a.clone(), "lb:test".into(), event.clone())
        .await?;
    db.rec_append(a.clone(), "lb:test".into(), event).await?;
    assert_eq!(db.rec_listens(a.clone(), "lb:test".into()).await?.len(), 1);
    assert!(
        db.rec_listens(b.clone(), "lb:test".into())
            .await?
            .is_empty()
    );
    let history = db.rec_history(a.clone(), Kind::Gems, 56).await?;
    assert!(history.recent.find(&track).is_some());
    assert_eq!(history.provider_engagement["Deezer"], 2);
    assert!(db.rec_history(b, k, 56).await?.recent.songs.is_empty());
    db.rec_request(a.clone(), k).await?;
    assert!(db.rec_claim(a.clone(), k, false).await?);
    db.rec_failed(a.clone(), k, GENERATION_FAILED).await?;
    drop(db);
    let reopened = Store::open(dir.path()).await?;
    assert_eq!(reopened.rec_job(a, k).await?.generation, j.generation);
    Ok(())
}

#[tokio::test]
async fn worker_requires_navidrome_and_resumes_when_available() -> Result<()> {
    use crate::{
        cookies::YouTubeCookies,
        navidrome::Navidrome,
        worker::{Library, playback::Playback, usage::LibraryUsage},
    };
    use axum::{
        Json, Router,
        extract::{Query, RawQuery},
        routing::get,
    };
    use serde_json::json;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path()).await?;
    let root = dir.path().join("music");
    std::fs::create_dir(&root)?;
    std::fs::write(root.join("Local track.mp3"), [])?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let account = Settings {
        url: format!("http://{}/", listener.local_addr()?),
        username: "fixture".into(),
        password: "fixture".into(),
        path_prefix: String::new(),
        report_playback: false,
    };
    let scope = owner(Some(&account));
    store
        .rec_append(
            scope.clone(),
            "player".into(),
            vec![(
                now() - DAY,
                Song {
                    remote: "original".into(),
                    ..Default::default()
                },
            )],
        )
        .await?;
    let c = Config {
        deezer: false,
        youtube: false,
        listenbrainz: false,
        musicbrainz: false,
        ..Default::default()
    };
    store
        .rec_settings(scope.clone(), c.clone(), next(&c, now()))
        .await?;
    store.save_navidrome_settings(Some(account)).await?;
    let online = Arc::new(AtomicBool::new(false));
    let check_online = online.clone();
    let scanned = Arc::new(AtomicBool::new(false));
    let check_scan = scanned.clone();
    let set_scan = scanned.clone();
    let synced = Arc::new(Mutex::new(vec![]));
    let writes = synced.clone();
    let searches = Arc::new(AtomicUsize::new(0));
    let count = searches.clone();
    let routes=Router::new()
        .route("/rest/search3.view",get(move|Query(q):Query<HashMap<String,String>>|{
            count.fetch_add(1, Ordering::SeqCst);
            let online = check_online.load(Ordering::SeqCst);
            let mut songs=vec![];
            if q["songOffset"]=="0"{
                songs.push(json!({"id":"original","title":"Unheard","artist":"Seed","album":"First album","duration":180}));
                songs.push(json!({"id":"blocked","title":"Unheard blocked song","artist":"Guest & ПОШЛАЯ  МОЛЛИ","album":"Another album","duration":205}));
                if check_scan.load(Ordering::SeqCst){songs.push(json!({"id":"installed","title":"Acquired","artist":"Band","album":"Record","duration":235}))}
            }
            async move{if online {
                Json(json!({"subsonic-response":{"status":"ok","searchResult3":{"song":songs}}}))
            } else {
                Json(json!({"subsonic-response":{"status":"failed","error":{"code":0,"message":"Unavailable"}}}))
            }}
        }))
        .route("/rest/startScan.view",get(move||{set_scan.store(true,Ordering::SeqCst);async{Json(json!({"subsonic-response":{"status":"ok"}}))}}))
        .route("/rest/createPlaylist.view",get(move|RawQuery(q):RawQuery|{
            writes.lock().unwrap().push(url::form_urlencoded::parse(q.unwrap_or_default().as_bytes()).filter(|(k,_)|k=="songId").map(|(_,v)|v.into_owned()).collect::<Vec<_>>());
            async{Json(json!({"subsonic-response":{"status":"ok","playlist":{"id":"managed"}}}))}
        }))
        .fallback(||async{Json(json!({"subsonic-response":{"status":"ok"}}))});
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let app = App {
        store: store.clone(),
        navidrome: Navidrome::new(&store).await?,
        providers: providers::Providers::new(store.clone())?,
        rec_wake: Default::default(),
        wake: Default::default(),
        auth: crate::web::Auth::new()?,
        doctor: Default::default(),
        doctor_wake: Default::default(),
        direct: Default::default(),
        watch_activity: Default::default(),
        cookies: YouTubeCookies::new(dir.path()),
        music_root: root.clone(),
        usage: LibraryUsage::new(root.clone()),
        playback: Playback::new(root.clone()),
        library: Library::new(root, store.download_settings().await?)?,
    };
    tick(&app).await?;
    for kind in KINDS {
        let offline = store.rec_job(scope.clone(), kind).await?;
        assert_eq!(offline.generation, 0);
        assert_eq!(offline.status, NAVIDROME_UNAVAILABLE);
    }
    assert_eq!(
        navidrome_library(&app, None).await.err(),
        Some(NAVIDROME_NOT_CONNECTED)
    );
    assert!(synced.lock().unwrap().is_empty());

    online.store(true, Ordering::SeqCst);
    for kind in KINDS {
        store.rec_request(scope.clone(), kind).await?;
    }
    tick(&app).await?;
    for kind in KINDS {
        let j = store.rec_job(scope.clone(), kind).await?;
        assert!(j.generation > 0);
        assert!(j.synced);
        assert!(
            j.playlist
                .tracks
                .iter()
                .all(|song| song.remote != "blocked")
        );
    }
    assert!(
        synced
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .all(|id| id != "blocked")
    );
    let mut j = store.rec_job(scope.clone(), Kind::Weekly).await?;
    let generation = j.generation;
    assert_eq!(j.playlist.tracks.len(), 1);
    j.playlist.tracks.push(Song {
        artist: "Band".into(),
        title: "Acquired".into(),
        album: "Record".into(),
        duration: 235,
        acquisition: "Scan requested".into(),
        ..Default::default()
    });
    store.rec_update(scope.clone(), Kind::Weekly, j).await?;
    tick(&app).await?;
    assert!(scanned.load(Ordering::SeqCst));
    tick(&app).await?;
    let mut j = store.rec_job(scope.clone(), Kind::Weekly).await?;
    assert_eq!(j.generation, generation);
    assert_eq!(j.playlist.tracks[1].acquisition, "Available");
    assert_eq!(j.remote.as_deref(), Some("managed"));
    assert_eq!(
        synced.lock().unwrap().last().unwrap(),
        &["original", "installed"]
    );
    assert!(app.direct.activity().is_empty());

    // A stale manual request must not put an already installed track back
    // into the download queue while we wait for the server to index it.
    j.playlist.tracks.push(Song {
        title: "Never indexed".into(),
        artist: "Band".into(),
        acquisition: AWAITING_SCAN.into(),
        ..Default::default()
    });
    store.rec_update(scope.clone(), Kind::Weekly, j).await?;
    store.rec_acquire(scope.clone(), generation, 2).await?;
    for attempt in 1..=3 {
        searches.store(0, Ordering::SeqCst);
        tick(&app).await?;
        assert!(searches.load(Ordering::SeqCst) > 0);
        searches.store(0, Ordering::SeqCst);
        for _ in 0..3 {
            tick(&app).await?;
        }
        assert_eq!(searches.load(Ordering::SeqCst), 0);
        let mut job = store.rec_job(scope.clone(), Kind::Weekly).await?;
        let missing = &mut job.playlist.tracks[2];
        if attempt < 3 {
            assert_eq!(missing.acquisition, AWAITING_SCAN);
            missing.scan_retry.as_mut().unwrap().retry_at = 0;
            store.rec_update(scope.clone(), Kind::Weekly, job).await?;
        } else {
            assert_eq!(missing.acquisition, SCAN_MISSED);
        }
    }
    store.rec_acquire(scope.clone(), generation, 2).await?;
    assert_eq!(
        store.rec_job(scope, Kind::Weekly).await?.playlist.tracks[2].acquisition,
        "Requested"
    );
    server.abort();
    Ok(())
}
