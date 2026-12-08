use std::sync::Arc;

use anyhow::Result;

use super::{Inventory, LibrarySong};
use crate::worker::library::normalize;

pub struct SongMatches {
    pub songs: Vec<Arc<LibrarySong>>,
    pub fallback: bool,
}

impl Inventory {
    pub async fn search(self: Arc<Self>, query: &str) -> Result<SongMatches> {
        let query = normalize(query);
        if query.is_empty() {
            return Ok(SongMatches {
                songs: self.songs.clone(),
                fallback: false,
            });
        }
        Ok(tokio::task::spawn_blocking(move || rank(&self.songs, &query)).await?)
    }
}

fn rank(songs: &[Arc<LibrarySong>], query: &str) -> SongMatches {
    let letters: Vec<_> = query.chars().collect();
    let tolerance = if letters.len() < 3 {
        0
    } else {
        (letters.len() / 4).max(1)
    };
    let mut rows = std::array::from_fn(|_| vec![0; letters.len() + 1]);
    let mut ranked: Vec<_> = songs
        .iter()
        .map(|song| {
            let score = match song.match_rank(query) {
                Some(rank) => (rank, 0, false, 0),
                None => {
                    let (distance, credit, length_difference) =
                        std::iter::once(song.sort_title.as_str())
                            .chain(song.search_credits.split('\0'))
                            .enumerate()
                            .map(|(index, field)| {
                                (
                                    substring_distance(&letters, field, &mut rows),
                                    index != 0,
                                    field.chars().count().abs_diff(letters.len()),
                                )
                            })
                            .min()
                            .unwrap_or((letters.len(), false, 0));
                    (
                        if distance <= tolerance { 4 } else { 5 },
                        distance,
                        credit,
                        length_difference,
                    )
                }
            };
            (score, song)
        })
        .collect();
    ranked.sort_by_key(|(score, _)| *score);
    let fallback = ranked
        .first()
        .is_some_and(|((rank, _, _, _), _)| *rank == 5);
    let songs = ranked
        .into_iter()
        .take_while(|((rank, _, _, _), _)| fallback || *rank < 5)
        .map(|(_, song)| song.clone())
        .collect();
    SongMatches { songs, fallback }
}

// Free leading and trailing characters let a typo match any part of a title or credit.
fn substring_distance(query: &[char], field: &str, rows: &mut [Vec<usize>; 3]) -> usize {
    let [earlier, previous, current] = rows;
    previous
        .iter_mut()
        .enumerate()
        .for_each(|(index, cell)| *cell = index);
    let mut best = query.len();
    let mut last = None;
    for letter in field.chars() {
        current[0] = 0;
        for (index, &target) in query.iter().enumerate() {
            let mut cost = (previous[index] + usize::from(letter != target))
                .min(previous[index + 1] + 1)
                .min(current[index] + 1);
            if index > 0 && last == Some(target) && letter == query[index - 1] {
                cost = cost.min(earlier[index - 1] + 1);
            }
            current[index + 1] = cost;
        }
        best = best.min(current[query.len()]);
        if best == 0 {
            break;
        }
        std::mem::swap(earlier, previous);
        std::mem::swap(previous, current);
        last = Some(letter);
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_typos_and_falls_back_only_when_nothing_is_close() {
        let song = |title: &str, artist: &str| {
            Arc::new(LibrarySong {
                duration: 0,
                recording_id: String::new(),
                artist_id: String::new(),
                isrc: String::new(),
                genre: String::new(),
                title: title.into(),
                artist: artist.into(),
                album: String::new(),
                sort_title: title.to_lowercase(),
                search_credits: artist.to_lowercase(),
                url: String::new(),
                mime: "audio/mpeg",
            })
        };
        let songs = [
            song("Unrelated", "Someone"),
            song("Night Signal", "Arcade"),
            song("Night Singal (Live)", "Arcade"),
        ];
        let matches = rank(&songs, "night singal");
        assert!(!matches.fallback);
        assert_eq!(
            matches
                .songs
                .iter()
                .map(|song| song.title.as_str())
                .collect::<Vec<_>>(),
            ["Night Singal (Live)", "Night Signal"]
        );
        let matches = rank(&songs, "arcdde");
        assert!(!matches.fallback);
        assert_eq!(matches.songs.len(), 2);
        let matches = rank(&songs, "zzzzzzzzzz");
        assert!(matches.fallback);
        assert_eq!(matches.songs.len(), 3);
    }
}
