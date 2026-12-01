use std::{collections::BTreeMap, fmt::Write, fs, io::ErrorKind, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use tokio::{process::Command, time::timeout};

use super::{LYRICS_LIMIT, Lyrics, synced};
use crate::catalog::source::video;

#[derive(Deserialize)]
struct Captions {
    events: Vec<Cue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cue {
    t_start_ms: u64,
    #[serde(default)]
    segs: Vec<Segment>,
}

#[derive(Deserialize)]
struct Segment {
    utf8: String,
}

fn caption_language(title: &str) -> &str {
    if title.chars().any(|c| matches!(c, 'ぁ'..='ヿ' | 'ｦ'..='ﾟ')) {
        "ja"
    } else if title.chars().any(|c| matches!(c, '가'..='힣')) {
        "ko"
    } else if title.chars().any(|c| matches!(c, '㐀'..='鿿')) {
        "zh.*,zh"
    } else {
        "en"
    }
}

fn to_lrc(data: Captions, duration: Option<u64>) -> Option<Lyrics> {
    let mut lines = BTreeMap::<u64, Vec<String>>::new();
    for cue in data.events {
        if duration.is_some_and(|duration| cue.t_start_ms / 1000 > duration)
            || cue.t_start_ms >= 60_000_000
        {
            continue;
        }
        let text: String = cue.segs.into_iter().map(|segment| segment.utf8).collect();
        for line in text.lines().map(str::trim).filter(|line| {
            line.chars().any(char::is_alphanumeric)
                && !(line.starts_with('[') && line.ends_with(']'))
        }) {
            let words = lines.entry(cue.t_start_ms / 10).or_default();
            if !words.iter().any(|words| words == line) {
                words.push(line.to_owned());
            }
        }
    }
    // Skip caption tracks consisting only of isolated annotations.
    if lines.len() < 4 {
        return None;
    }
    let mut lrc = String::new();
    for (time, lines) in lines {
        for line in lines {
            writeln!(
                lrc,
                "[{:02}:{:02}.{:02}]{line}",
                time / 6000,
                time / 100 % 60,
                time % 100
            )
            .ok()?;
        }
    }
    synced(&lrc)
}

pub(super) async fn lyrics(id: &str, title: &str, duration: Option<u64>) -> Result<Option<Lyrics>> {
    if !video(id) {
        return Ok(None);
    }
    let temp = tempfile::tempdir().context("Create temporary caption directory")?;
    let output = timeout(
        Duration::from_secs(30),
        Command::new("yt-dlp")
            .args([
                "--ignore-config",
                "--js-runtimes",
                "node",
                "--no-playlist",
                "--skip-download",
                "--ignore-no-formats-error",
                "--quiet",
                "--no-progress",
                "--write-subs",
                "--no-write-auto-subs",
                "--sub-langs",
                caption_language(title),
                "--sub-format",
                "json3",
                "--output",
            ])
            .arg(temp.path().join("lyrics.%(ext)s"))
            .arg("--")
            .arg(format!("https://www.youtube.com/watch?v={id}"))
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("YouTube caption lookup timed out")?
    .context("Run yt-dlp for captions")?;
    ensure!(
        output.status.success(),
        "YouTube caption lookup failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    for entry in fs::read_dir(temp.path())? {
        let entry = entry?;
        if entry.path().extension().is_none_or(|ext| ext != "json3") {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() || metadata.len() > (LYRICS_LIMIT * 4) as u64 {
            continue;
        }
        let data = fs::read(entry.path())?;
        if let Ok(captions) = serde_json::from_slice(&data)
            && let Some(lyrics) = to_lrc(captions, duration)
        {
            return Ok(Some(lyrics));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sorts_and_deduplicates_caption_cues_and_ignores_annotations() {
        let captions = serde_json::from_value(json!({"events": [
            {"tStartMs": 5200, "segs": [{"utf8": "Later"}]},
            {"tStartMs": 600, "segs": [{"utf8": "[Instrumental]"}]},
            {"tStartMs": 820, "segs": [{"utf8": "First"}, {"utf8": " line"}]},
            {"tStartMs": 820, "segs": [{"utf8": "First line"}]},
            {"tStartMs": 2300, "segs": [{"utf8": "Second"}]},
            {"tStartMs": 3050, "segs": [{"utf8": "Third"}]},
            {"tStartMs": 81000, "segs": [{"utf8": "After the end"}]},
        ]}))
        .unwrap();
        assert_eq!(caption_language("プラズマ - Plasma"), "ja");
        assert_eq!(
            to_lrc(captions, Some(6)).unwrap().file().1,
            "[00:00.82]First line\n[00:02.30]Second\n[00:03.05]Third\n[00:05.20]Later"
        );
    }
}
