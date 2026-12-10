use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};

use crate::{navidrome::Settings, web::App, worker::playback::audio_url};

use super::model::{Config, Kind, Playlist, Pool, Song};

pub(crate) const DIR: &str = "kanade Trials";

pub(super) fn prefix(scope: &str) -> String {
    format!("{DIR}/{:x}", Sha256::digest(scope))
}

fn action(config: &Config, song: &Song) -> &'static str {
    match song.rating {
        _ if song.favourite || song.rating == 5 => "favourite",
        0 => "",
        rating if rating <= config.discard_rating => "song",
        rating if rating >= config.keep_rating => "more",
        _ => "",
    }
}

fn checked_path(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(_))),
        "Invalid recommendation file path"
    );
    let mut path = root.to_path_buf();
    for part in relative.components() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => ensure!(
                !metadata.is_symlink(),
                "Recommendation path contains a symbolic link"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

fn retire(source: &Path, destination: Option<&Path>) -> Result<()> {
    ensure!(source.is_file(), "Trial recording is missing");
    let cover = source.with_file_name("cover.jpg");
    let lyrics = [source.with_extension("lrc"), source.with_extension("txt")];
    if let Some(destination) = destination {
        fs::create_dir_all(destination.parent().expect("recording destination parent"))?;
        // Publish without replacing a library recording. Moving the same tagged file lets
        // Navidrome retain the recording's persistent ID and annotations on rescan.
        if let Err(error) = fs::hard_link(source, destination)
            && !(error.kind() == std::io::ErrorKind::AlreadyExists
                && same_file::is_same_file(source, destination)?)
        {
            return Err(error.into());
        }
        for (from, to) in lyrics
            .iter()
            .zip([
                destination.with_extension("lrc"),
                destination.with_extension("txt"),
            ])
            .chain(std::iter::once((
                &cover,
                destination.with_file_name("cover.jpg"),
            )))
        {
            if from.is_file() && !to.exists() {
                // Sidecar failures cannot prevent promoting the audio.
                let _ = fs::hard_link(from, to);
            }
        }
    }
    fs::remove_file(source)?;
    for path in lyrics.iter().chain(std::iter::once(&cover)) {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

pub(super) async fn review(
    app: &App,
    account: &Settings,
    scope: &str,
    kind: Kind,
    config: &Config,
    previous: &Playlist,
    pool: &mut Pool,
) -> Result<()> {
    let mut ratings = Vec::new();
    for previous in &previous.tracks {
        let Some(index) = pool.find(previous) else {
            continue;
        };
        let song = &pool.songs[index];
        if !song.remote.is_empty() {
            ratings.push((song.clone(), action(config, song)));
        }
    }
    let mut removed = Vec::new();
    let mut scan = false;
    let scope_hash = format!("{:x}", Sha256::digest(scope));
    let root = &app.music_root;
    for (relative, destination) in app.store.rec_trials(scope.into(), kind).await? {
        let relative_path = Path::new(&relative);
        let permanent = Path::new(&destination);
        let mut parts = relative_path.components();
        let trial_dir = parts.next().and_then(|part| part.as_os_str().to_str());
        ensure!(
            trial_dir.is_some_and(|dir| dir.ends_with(" Trials") && !permanent.starts_with(dir))
                && parts
                    .next()
                    .is_some_and(|part| part.as_os_str() == scope_hash.as_str())
                && !permanent.starts_with(DIR),
            "Invalid trial recording location"
        );
        let source = checked_path(root, relative_path)?;
        let Some(url) = audio_url(root, &source) else {
            continue;
        };
        let Some(song) = pool
            .songs
            .iter()
            .find(|song| !song.remote.is_empty() && song.local == url)
        else {
            continue;
        };
        let decision = action(config, song);
        if decision.is_empty() || !source.is_file() {
            continue;
        }
        let destination = if decision == "song" {
            None
        } else {
            Some(checked_path(root, permanent)?)
        };
        if let Err(error) = retire(&source, destination.as_deref()) {
            eprintln!("Keep trial recording for later review: {error}");
            continue;
        }
        app.store.rec_finish_trial(scope.into(), relative).await?;
        ratings.push((song.clone(), decision));
        if let Some(destination) = destination {
            let song = pool
                .songs
                .iter_mut()
                .find(|song| song.local == url)
                .expect("matched trial");
            song.local = audio_url(root, &destination).unwrap_or_default();
            song.temporary = false;
        } else {
            removed.push(song.remote.clone());
        }
        scan = true;
    }
    app.store.rec_ratings(scope.into(), ratings).await?;
    if !removed.is_empty() {
        let mut remaining = Pool::default();
        for song in std::mem::take(pool).songs {
            if !removed.contains(&song.remote) {
                remaining.insert(song);
            }
        }
        *pool = remaining;
    }
    if scan && let Err(error) = app.navidrome.scan_recommendations(account).await {
        eprintln!("Awaiting Navidrome's next library scan: {error}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favourites_override_discards_and_unrated_trials_stay_pending() {
        let config = Config::default();
        let mut song = Song::default();
        assert_eq!(action(&config, &song), "");
        song.rating = 3;
        assert_eq!(action(&config, &song), "song");
        song.favourite = true;
        assert_eq!(action(&config, &song), "favourite");
        song.favourite = false;
        song.rating = 4;
        assert_eq!(action(&config, &song), "more");
        song.rating = 5;
        assert_eq!(action(&config, &song), "favourite");
    }

    #[test]
    fn promotion_keeps_tags_and_sidecars_and_never_overwrites_a_recording() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("trial/song.mp3");
        let target = temporary.path().join("library/song.mp3");
        fs::create_dir_all(source.parent().unwrap())?;
        fs::create_dir_all(target.parent().unwrap())?;
        fs::write(&source, b"tagged audio")?;
        fs::write(source.with_extension("lrc"), b"lyrics")?;
        fs::write(&target, b"existing audio")?;
        assert!(retire(&source, Some(&target)).is_err());
        assert_eq!(fs::read(&target)?, b"existing audio");
        assert!(source.is_file());
        fs::remove_file(&target)?;
        fs::hard_link(&source, &target)?;
        retire(&source, Some(&target))?;
        assert!(!source.exists());
        assert_eq!(fs::read(&target)?, b"tagged audio");
        assert_eq!(fs::read(target.with_extension("lrc"))?, b"lyrics");
        Ok(())
    }
}
