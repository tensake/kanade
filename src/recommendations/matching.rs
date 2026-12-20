use std::collections::BTreeSet;

use super::model::{Song, norm};

fn words(value: &str) -> String {
    norm(
        &value
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { ' ' })
            .collect::<String>(),
    )
}

fn title_parts(value: &str) -> BTreeSet<String> {
    let title = value.replace(['–', '—'], "-").replace('／', "/");
    title
        .split(" - ")
        .flat_map(|part| part.split(" / "))
        .filter_map(|part| {
            let segments = part.split(['(', ')', '[', ']', '（', '）', '【', '】']);
            let name = segments
                .map(words)
                .filter_map(|segment| {
                    if segment.starts_with("feat ")
                        || segment.starts_with("ft ")
                        || segment.starts_with("featuring ")
                    {
                        return None;
                    }
                    let end = [" feat ", " ft ", " featuring "]
                        .into_iter()
                        .filter_map(|separator| segment.find(separator))
                        .min()
                        .unwrap_or(segment.len());
                    Some(segment[..end].to_owned())
                })
                .filter(|name| !name.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            (!name.is_empty()).then_some(name)
        })
        .collect()
}

fn editions(parts: &BTreeSet<String>) -> BTreeSet<&'static str> {
    // Check every part so that splitting a bilingual title cannot hide a version marker.
    [
        ("cover", &["cover", "歌ってみた"][..]),
        ("self cover", &["self cover"][..]),
        ("live", &["live", "concert"][..]),
        ("remix", &["remix", "rework", "dub"][..]),
        ("edit", &["edit", "radio mix"][..]),
        (
            "instrumental",
            &["instrumental", "karaoke", "off vocal"][..],
        ),
        ("acoustic", &["acoustic", "unplugged"][..]),
        ("sped up", &["sped up", "speed up", "nightcore"][..]),
        ("slowed", &["slowed", "slow reverb"][..]),
        ("extended", &["extended"][..]),
        ("remaster", &["remaster", "remastered"][..]),
        ("demo", &["demo"][..]),
    ]
    .into_iter()
    .filter_map(|(edition, phrases)| {
        parts
            .iter()
            .any(|title| {
                let title = format!(" {title} ");
                phrases
                    .iter()
                    .any(|phrase| title.contains(&format!(" {phrase} ")))
            })
            .then_some(edition)
    })
    .collect()
}

fn artist_names(artist: &str) -> Vec<String> {
    let artist = norm(artist)
        .replace(" & ", ",")
        .replace(" feat. ", ",")
        .replace(" feat ", ",")
        .replace(" ft. ", ",")
        .replace(" featuring ", ",");
    artist
        .split(',')
        .map(|name| words(name.trim().trim_end_matches(" - topic")))
        .filter(|name| !name.is_empty())
        .collect()
}

fn same_artist(expected: &Song, candidate: &Song) -> bool {
    let expected = artist_names(&expected.artist);
    let candidate = artist_names(&candidate.artist);
    expected.first().is_some_and(|first| {
        candidate.first() == Some(first)
            || (expected.len() > 1 && expected.iter().all(|name| candidate.contains(name)))
    })
}

fn same_album(expected: &Song, candidate: &Song) -> bool {
    let album = title_parts(&expected.album);
    !album.is_disjoint(&title_parts(&candidate.album))
}

fn score(expected: &Song, candidate: &Song, artist_alias: bool) -> Option<(bool, bool, bool, u64)> {
    if !expected.video.is_empty() && expected.video == candidate.video {
        return Some((true, true, true, u64::MAX));
    }

    // Even a same-album match permits at most four seconds of drift.
    let duration = (expected.duration > 0 && candidate.duration > 0)
        .then(|| expected.duration.abs_diff(candidate.duration));
    if duration.is_some_and(|offset| offset > 4) {
        return None;
    }
    let wanted = title_parts(&expected.title);
    let found = title_parts(&candidate.title);
    if wanted.is_disjoint(&found) || editions(&wanted) != editions(&found) {
        return None;
    }
    let artist = same_artist(expected, candidate);
    let album = same_album(expected, candidate);
    if !artist && !(artist_alias && album) {
        return None;
    }
    if duration.map_or(!artist || !album, |offset| !album && offset > 2) {
        return None;
    }
    Some((
        false,
        album,
        artist,
        duration.map_or(0, |difference| 5 - difference),
    ))
}

/// Return verified candidates in preference order while keeping equally plausible editions apart.
pub(super) fn youtube_matches(expected: &Song, candidates: Vec<Song>) -> Vec<Song> {
    let channels: BTreeSet<_> = candidates
        .iter()
        .filter(|song| !song.channel.is_empty() && same_artist(expected, song))
        .map(|song| song.channel.clone())
        .collect();
    let mut candidates: Vec<_> = candidates
        .into_iter()
        .filter_map(|song| {
            Some((
                score(expected, &song, channels.contains(&song.channel))?,
                song,
            ))
        })
        .collect();
    candidates.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    let Some((best, first)) = candidates.first() else {
        return Vec::new();
    };
    if candidates
        .iter()
        .skip(1)
        .take_while(|(rank, _)| rank == best)
        .any(|(_, other)| {
            other.video != first.video
                && !(best.1
                    && same_album(first, other)
                    && artist_names(&first.artist) == artist_names(&other.artist)
                    && first.duration.abs_diff(other.duration) <= 2)
        })
    {
        return Vec::new();
    }

    let mut ids = BTreeSet::new();
    candidates
        .into_iter()
        .map(|(_, song)| song)
        .filter(|song| ids.insert(song.video.clone()))
        .collect()
}

pub(super) fn unique_recording(expected: &Song, candidates: Vec<Song>) -> Option<Song> {
    let wanted = title_parts(&expected.title);
    let mut videos = BTreeSet::new();
    let mut matches = candidates.into_iter().filter(|song| {
        let found = title_parts(&song.title);
        !wanted.is_disjoint(&found)
            && editions(&wanted) == editions(&found)
            && same_artist(expected, song)
            && videos.insert(song.video.clone())
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

pub(super) fn file_match(file: &Song, candidates: &[Song]) -> Option<usize> {
    if file.title.is_empty()
        || file.album.is_empty()
        || file.artist.is_empty()
        || file.duration == 0
    {
        return None;
    }
    let artists = |s: &str| s.split(['•', ',', ';']).map(norm).collect::<Vec<_>>();
    let credits = artists(&file.artist);
    let mut matches = candidates.iter().enumerate().filter(|(_, song)| {
        !song.remote.is_empty()
            && song.title == file.title
            && song.album == file.album
            && song.duration.abs_diff(file.duration) <= 1
            && artists(&song.artist) == credits
    });
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

pub(super) fn library_match(expected: &Song, candidates: &[Song]) -> Option<usize> {
    let mut best = None;
    let mut tied = false;
    for (index, candidate) in candidates
        .iter()
        .enumerate()
        .filter(|(_, song)| song.owned())
    {
        let Some(rank) = score(expected, candidate, false) else {
            continue;
        };
        if best.is_none_or(|(old, _)| rank > old) {
            best = Some((rank, index));
            tied = false;
        } else if best.is_some_and(|(old, _)| rank == old) {
            tied = true;
        }
    }
    best.filter(|_| !tied).map(|(_, index)| index)
}

pub(super) fn query_title(title: &str) -> String {
    title_parts(title)
        .into_iter()
        .max_by_key(|part| part.chars().count())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, artist: &str, album: &str, duration: u64, video: &str) -> Song {
        Song {
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            duration,
            video: video.into(),
            ..Default::default()
        }
    }

    #[test]
    fn accepts_bilingual_titles_and_additional_credits_from_live_failures() {
        for (expected, actual) in [
            (
                song("Frail Flight", "Chenomio", "Kasane Interlink", 155, ""),
                song(
                    "フレフラ - Frail Flight (feat. Kasane Teto)",
                    "Chenomio, Kasane Teto",
                    "Kasane Interlink",
                    156,
                    "L_73pcQWevM",
                ),
            ),
            (
                song(
                    "UNDEAD (feat. HATSUNE MIKU) [Cover]",
                    "takaokamizuki",
                    "UNDEAD (feat. HATSUNE MIKU) [Cover]",
                    182,
                    "",
                ),
                song(
                    "UNDEAD - Undead [Cover] (feat. HATSUNE MIKU)",
                    "takaokamizuki",
                    "Undead [Cover]",
                    183,
                    "PLUiDwEiv-w",
                ),
            ),
            (
                song(
                    "CARNIVAL HAPPY (BUG EFFECT Ver.)",
                    "Kairiki Bear",
                    "バグエフェクト",
                    154,
                    "",
                ),
                song(
                    "カーニバルハッピー (BUG EFFECT Ver.) - CARNIVAL HAPPY (BUG EFFECT Ver.)",
                    "Kairiki bear",
                    "BUG EFFECT",
                    155,
                    "2g5E-ChVka4",
                ),
            ),
            (
                song("Speechless", "S3RL", "Speechless", 199, ""),
                song("Speechless", "S3RL, Lida", "Speechless", 199, "JYnzJ4xxpoQ"),
            ),
        ] {
            let video = actual.video.clone();
            assert_eq!(youtube_matches(&expected, vec![actual])[0].video, video);
        }
    }

    #[test]
    fn verifies_an_artist_alias_without_selecting_the_self_cover() {
        let expected = song(
            "DaiDaiDaiDaiDaikirai",
            "Amala",
            "DaiDaiDaiDaiDaikirai",
            156,
            "",
        );
        let mut original = song(
            "ダイダイダイダイダイキライ - DaiDaiDaiDaiDaikirai",
            "雨良",
            "DaiDaiDaiDaiDaikirai",
            157,
            "AL8HMsmvBBI",
        );
        let mut cover = song(
            "DaiDaiDaiDaiDaikirai (Self Cover)",
            "雨良",
            "DaiDaiDaiDaiDaikirai",
            156,
            "HObfHjmB7nU",
        );
        let mut alias = song(
            "DaiDaiDaiDaiDaikirai (BIGFIGHT REMIX)",
            "amala",
            "",
            142,
            "yDb3HpGDWFM",
        );
        for candidate in [&mut original, &mut cover, &mut alias] {
            candidate.channel = "official-artist".into();
        }
        assert!(youtube_matches(&expected, vec![original.clone()]).is_empty());
        let results = youtube_matches(&expected, vec![cover, alias, original.clone()]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].video, original.video);
    }

    #[test]
    fn unknown_duration_requires_one_recording_with_the_same_credits_and_edition() {
        let expected = song("Speechless", "S3RL", "", 0, "");
        let same = song("Speechless", "S3RL", "", 199, "JYnzJ4xxpoQ");
        let remix = song("Speechless (Remix)", "S3RL", "", 172, "yDb3HpGDWFM");
        let other = song("Speechless", "Other Artist", "", 199, "mnWcKMNxiOM");
        assert_eq!(
            unique_recording(&expected, vec![other, remix, same.clone(), same.clone()])
                .unwrap()
                .video,
            same.video
        );
        let alternative = song("Speechless", "S3RL", "", 231, "o16nGN4E_rw");
        assert!(unique_recording(&expected, vec![same, alternative]).is_none());
    }

    #[test]
    fn rejects_alternate_editions_and_equally_plausible_recordings() {
        let expected = song("Speechless", "S3RL", "", 199, "");
        let edit = song(
            "Speechless - DJ Edit",
            "S3RL",
            "Speechless (DJ Edit)",
            199,
            "mnWcKMNxiOM",
        );
        let remix = song(
            "Speechless (Remix)",
            "S3RL",
            "Speechless",
            199,
            "abcdefghijkl",
        );
        assert!(youtube_matches(&expected, vec![edit, remix]).is_empty());

        let first = song("Speechless", "S3RL", "Single", 199, "JYnzJ4xxpoQ");
        let second = song("Speechless", "S3RL", "Another album", 199, "o16nGN4E_rw");
        assert!(youtube_matches(&expected, vec![first.clone(), second]).is_empty());
        assert_eq!(
            youtube_matches(&expected, vec![first.clone(), first]).len(),
            1
        );
    }
}
