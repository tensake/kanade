use super::*;
use crate::worker::doctor::{Doctor, Phase, Run, plan};
use crate::{
    catalog::Lyrics,
    worker::doctor::refine::{picture_size, read_picture},
};

async fn fixture(directory: &Path, name: &str, hz: u32) -> Result<PathBuf> {
    let output = directory.join(name);
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={hz}:duration=1"),
            "-metadata",
            "artist=The Band",
            "-metadata",
            "album=One Album",
            "-metadata",
            "title=One Song",
        ])
        .arg(&output);
    run(command, 15).await?;
    Ok(output)
}

async fn cover_fixture(path: &Path, size: u32) -> Result<()> {
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color=blue:s={size}x{size}"),
            "-frames:v",
            "1",
            "-threads",
            "1",
            "-update",
            "1",
        ])
        .arg(path);
    run(command, 15).await?;
    Ok(())
}

fn ffmpeg_available() -> bool {
    // The binary is installed by the container. Cargo tests can also run without media tools.
    ["ffmpeg", "ffprobe"].iter().all(|binary| {
        std::process::Command::new(binary)
            .arg("-version")
            .output()
            .is_ok_and(|output| output.status.success())
    })
}

#[tokio::test]
async fn quarantines_exact_audio_and_preserves_lyrics_and_watch_paths() -> Result<()> {
    if !ffmpeg_available() {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let store = Store::open(temp.path()).await?;
    let root = temp.path().join("music");
    let library = crate::worker::Library::new(
        root.clone(),
        crate::settings::DownloadSettings::new("mp3", crate::settings::DEFAULT_LAYOUT.into())?,
    )?;
    let duplicate_folder = root.join("Extra copy/One Album");
    fs::create_dir_all(&duplicate_folder)?;
    let first = fixture(&duplicate_folder, "copy.flac", 440).await?;
    let cover = duplicate_folder.join("cover.jpg");
    cover_fixture(&cover, 64).await?;
    let cover_contents = fs::read(&cover)?;
    let second = fixture(&root, "with lyrics.wav", 440).await?;
    let alternate = root.join("alternate.flac");
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=600:duration=1",
            "-metadata",
            "artist=The Band",
            "-metadata",
            "album=Other Release",
            "-metadata",
            "title=One Song",
        ])
        .arg(&alternate);
    run(command, 15).await?;
    fs::write(second.with_extension("lrc"), "[00:00.50]Fixture lyrics")?;
    store.remember_install("fixture", Some(&second)).await?;
    let doctor = Doctor::default();
    let options = Options::new(
        "mp3",
        "128",
        crate::settings::DEFAULT_LAYOUT.into(),
        true,
        false,
        false,
        true,
    )?;
    let mut catalog = Catalog::new()?;
    doctor.queue_analysis(options.clone(), None, "All".into())?;
    assert!(doctor.run_next(&library, &mut catalog, &store).await);
    let review = doctor.status();
    assert!(review.phase == Phase::Review);
    assert_eq!((review.duplicate_candidates, review.fingerprinted), (2, 2));
    assert_eq!(
        (
            review.songs,
            review.planned,
            review.planned_albums,
            review.duplicates
        ),
        (3, 3, 2, 1)
    );
    assert!(first.exists() && second.exists() && alternate.exists());
    assert_eq!(
        doctor.duplicate_paths(None, review.id, &root),
        Some(vec!["Extra copy/One Album/copy.flac".into()])
    );
    assert!(doctor.duplicate_paths(Some(1), review.id, &root).is_none());
    assert!(doctor.queue_optimization(review.id, Some(1)).is_err());
    assert!(doctor.queue_optimization(review.id + 1, None).is_err());
    assert!(doctor.quarantine_preview(None, review.id, &root).is_none());
    assert!(doctor.delete_quarantine(None, review.id, &root).is_err());
    doctor.queue_optimization(review.id, None)?;
    assert!(doctor.run_next(&library, &mut catalog, &store).await);
    let result = doctor.status();
    assert!(result.phase == Phase::Complete);
    assert_eq!(
        (result.processed, result.changed, result.errors),
        (3, 3, 0),
        "{:?}",
        result.messages
    );
    assert!(!first.exists() && !second.exists() && !alternate.exists());
    assert!(!root.join("Extra copy").exists());
    let audio = root.join("The Band/One Album/One Song.mp3");
    assert!(audio.is_file());
    assert_eq!(
        fs::read_to_string(audio.with_extension("lrc"))?,
        "[00:00.50]Fixture lyrics"
    );
    assert_eq!(fs::read_dir(root.join(DUPLICATES))?.count(), 1);
    let db = tokio_rusqlite::rusqlite::Connection::open(temp.path().join("audio-audit.sqlite3"))?;
    let path: String = db.query_row(
        "SELECT path FROM installed_tracks WHERE track_key='fixture'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(Path::new(&path), audio);
    assert_eq!(result.quarantined, 1);
    assert!(
        doctor
            .quarantine_preview(Some(1), result.id, &root)
            .is_none()
    );
    let preview = doctor.quarantine_preview(None, result.id, &root).unwrap();
    assert_eq!(preview.len(), 1);
    assert_eq!(preview[0].keep, "The Band/One Album/One Song.mp3");
    let quarantined = root.join(&preview[0].delete[0]);
    assert!(quarantined.starts_with(root.join(DUPLICATES)) && quarantined.is_file());
    assert_eq!(preview[0].delete.len(), 2);
    let quarantined_cover = root.join(&preview[0].delete[1]);
    assert_eq!(fs::read(&quarantined_cover)?, cover_contents);

    let moved_keeper = audio.with_extension("backup");
    fs::rename(&audio, &moved_keeper)?;
    let blocked = doctor.delete_quarantine(None, result.id, &root)?;
    assert_eq!((blocked.quarantined, blocked.deleted), (1, 0));
    assert!(quarantined.is_file());
    fs::rename(moved_keeper, &audio)?;

    let removed = doctor.delete_quarantine(None, result.id, &root)?;
    assert_eq!((removed.quarantined, removed.deleted), (0, 1));
    assert!(!quarantined.exists());
    assert!(!quarantined_cover.exists());
    assert!(audio.is_file() && audio.with_extension("lrc").is_file());
    assert_eq!(doctor.delete_quarantine(None, result.id, &root)?.deleted, 1);
    doctor.queue_analysis(options, None, "All".into())?;
    doctor.run_next(&library, &mut catalog, &store).await;
    let status = doctor.status();
    assert_eq!((status.duplicate_candidates, status.fingerprinted), (0, 0));
    assert_eq!(
        (status.planned, status.optimized),
        (0, 2),
        "{} / {:?}",
        serde_json::to_string(&status)?,
        tags(&audio)?
            .primary_tag()
            .map(|tag| tag.items().collect::<Vec<_>>())
    );
    Ok(())
}

#[tokio::test]
async fn keeps_shared_cover_and_quarantines_duplicate_lyrics() -> Result<()> {
    if !ffmpeg_available() {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let store = Store::open(temp.path()).await?;
    let library = crate::worker::Library::new(
        temp.path().join("music"),
        crate::settings::DownloadSettings::new("mp3", crate::settings::DEFAULT_LAYOUT.into())?,
    )?;
    let root = &library.root;
    let shared = root.join("shared album");
    fs::create_dir(&shared)?;
    let keeper = fixture(root, "keeper.flac", 440).await?;
    let duplicate = fixture(&shared, "duplicate.flac", 440).await?;
    let other = fixture(&shared, "different.flac", 560).await?;
    let cover = shared.join("cover.jpg");
    cover_fixture(&cover, 64).await?;
    let cover_contents = fs::read(&cover)?;
    fs::copy(&cover, root.join("cover.jpg"))?;
    fs::write(keeper.with_extension("lrc"), "[00:00.50]Kept lyrics")?;
    fs::write(
        duplicate.with_extension("lrc"),
        "[00:00.50]Duplicate lyrics",
    )?;

    let doctor = Doctor::default();
    let mut catalog = Catalog::new()?;
    let options = Options::new("keep", "", String::new(), false, false, false, true)?;
    doctor.queue_analysis(options, None, "All".into())?;
    assert!(doctor.run_next(&library, &mut catalog, &store).await);
    let status = doctor.status();
    assert_eq!((status.planned, status.duplicates), (1, 1));
    assert_eq!((status.duplicate_candidates, status.fingerprinted), (3, 3));
    doctor.queue_optimization(status.id, None)?;
    assert!(doctor.run_next(&library, &mut catalog, &store).await);
    let status = doctor.status();
    assert_eq!((status.quarantined, status.errors), (1, 0));
    assert!(keeper.is_file() && other.is_file() && !duplicate.exists());
    assert!(!duplicate.with_extension("lrc").exists());
    assert_eq!(fs::read(&cover)?, cover_contents);

    let preview = doctor.quarantine_preview(None, status.id, root).unwrap();
    assert_eq!(preview[0].delete.len(), 2);
    assert_eq!(
        fs::read(root.join(&preview[0].delete[1]))?,
        b"[00:00.50]Duplicate lyrics"
    );
    assert_eq!(doctor.delete_quarantine(None, status.id, root)?.deleted, 1);
    assert!(cover.is_file() && other.is_file());
    Ok(())
}

#[tokio::test]
async fn applies_cover_and_lyrics_atomically_and_rejects_a_changed_source() -> Result<()> {
    if !ffmpeg_available() {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let store = Store::open(temp.path()).await?;
    let root = fs::canonicalize(temp.path())?;
    let audio = fixture(&root, "song.flac", 440).await?;
    let cover_path = root.join("cover.jpg");
    let upgraded = root.join("new.jpg");
    cover_fixture(&cover_path, 64).await?;
    cover_fixture(&upgraded, 800).await?;
    let doctor = Run::default();
    let options = Options::new("keep", "", String::new(), false, true, true, false)?;
    let plan = plan::analyze(&root, options.clone(), &doctor, None, &Default::default())?;
    let item = &plan.tracks[0];
    assert!(item.cover && item.lyrics);
    fs::write(audio.with_extension("lrc"), "")?;
    let cover = read_picture(&upgraded)?;
    assert!(
        apply(
            &root,
            item,
            &options,
            Updates {
                cover: Some(cover),
                lyrics: Some(Lyrics::Timed("[00:00.50]New lyrics".into())),
                ..Default::default()
            },
            &store,
            &doctor
        )
        .await?
    );
    assert_eq!(picture_size(&read_picture(&cover_path)?), 800);
    assert_eq!(
        picture_size(&tags(&audio)?.primary_tag().unwrap().pictures()[0]),
        800
    );
    assert_eq!(
        fs::read_to_string(audio.with_extension("lrc"))?,
        "[00:00.50]New lyrics"
    );
    let final_audio = fs::read(&audio)?;
    assert!(
        apply(&root, item, &options, Updates::default(), &store, &doctor)
            .await
            .is_err()
    );
    assert_eq!(fs::read(audio)?, final_audio);
    Ok(())
}

#[tokio::test]
async fn defers_unavailable_sidecars_until_retry_or_file_change() -> Result<()> {
    if !ffmpeg_available() {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let root = fs::canonicalize(temp.path())?;
    let audio = fixture(&root, "song.flac", 440).await?;
    let stamp = serde_json::to_vec(&Stamp::read(&audio)?)?;
    let store = Store::open(&root).await?;
    store
        .record_doctor_sidecar_retry(&audio, stamp.clone(), None, Some(Duration::from_secs(60)))
        .await?;
    store
        .record_doctor_sidecar_retry(&audio, stamp, Some(Duration::ZERO), None)
        .await?;
    drop(store);
    let store = Store::open(&root).await?;
    let retries = store.doctor_sidecar_retries().await?;
    let options = Options::new("keep", "", String::new(), false, true, true, false)?;
    let run = Run::default();
    let plan = plan::analyze(&root, options.clone(), &run, None, &retries)?;
    assert!(plan.tracks[0].cover && !plan.tracks[0].lyrics);
    assert_eq!(run.snapshot().deferred_sidecars, 1);

    let lyrics_only = Options::new("keep", "", String::new(), false, false, true, false)?;
    let plan = plan::analyze(&root, lyrics_only.clone(), &run, None, &retries)?;
    assert!(!plan.tracks[0].needs_work());
    assert_eq!((run.snapshot().planned, run.snapshot().optimized), (0, 0));
    fs::write(audio.with_extension("lrc"), "[00:00.50]Fixture lyrics")?;
    plan::analyze(&root, lyrics_only, &run, None, &retries)?;
    assert_eq!(
        (run.snapshot().deferred_sidecars, run.snapshot().optimized),
        (0, 1)
    );
    fs::remove_file(audio.with_extension("lrc"))?;

    let replacement = fixture(&root, "replacement.flac", 540).await?;
    fs::rename(replacement, audio)?;
    let plan = plan::analyze(&root, options, &run, None, &retries)?;
    assert!(plan.tracks[0].cover && plan.tracks[0].lyrics);
    assert_eq!(run.snapshot().deferred_sidecars, 0);
    Ok(())
}
