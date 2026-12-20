use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const DAY: i64 = 86400;
pub const PERMANENTLY_BLOCKED_ARTIST: &str = "Пошлая Молли";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Weekly,
    Forgotten,
    Nostalgia,
    Library,
    Gems,
}
pub const KINDS: [Kind; 5] = [
    Kind::Weekly,
    Kind::Forgotten,
    Kind::Nostalgia,
    Kind::Library,
    Kind::Gems,
];
impl Kind {
    pub fn key(self) -> &'static str {
        match self {
            Self::Weekly => "weekly",
            Self::Forgotten => "forgotten",
            Self::Nostalgia => "nostalgia",
            Self::Library => "library",
            Self::Gems => "gems",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Weekly => "Discover Weekly",
            Self::Forgotten => "Forgotten Favourites",
            Self::Nostalgia => "Nostalgia",
            Self::Library => "Discover from Library",
            Self::Gems => "Hidden Gems",
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            Self::Weekly => "Unheard songs from familiar and related artists.",
            Self::Forgotten => "Old favourites you haven’t played in a while.",
            Self::Nostalgia => "Songs that soundtracked an earlier month of your listening.",
            Self::Library => "Overlooked songs already in your collection.",
            Self::Gems => "Less widely heard recordings that fit your taste.",
        }
    }
    pub fn external(self) -> bool {
        matches!(self, Self::Weekly | Self::Gems)
    }
    pub fn parse(key: &str) -> Option<Self> {
        KINDS.into_iter().find(|k| k.key() == key)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub sizes: BTreeMap<String, usize>,
    pub disabled: BTreeSet<String>,
    pub artist_blacklist: BTreeSet<String>,
    pub deezer: bool,
    pub youtube: bool,
    pub listenbrainz: bool,
    pub musicbrainz: bool,
    pub username: String,
    pub acquire: bool,
    pub discard_rating: u8,
    pub keep_rating: u8,
    pub days: i64,
    pub hour: i64,
    pub cooldown: i64,
    pub diversity: usize,
    pub forgotten_days: i64,
    pub forgotten_plays: u32,
    pub library_days: i64,
    pub library_plays: u32,
    pub obscurity: u32,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            sizes: KINDS
                .map(|k| (k.key().into(), if k == Kind::Gems { 20 } else { 30 }))
                .into(),
            disabled: Default::default(),
            artist_blacklist: Default::default(),
            deezer: true,
            youtube: true,
            listenbrainz: true,
            musicbrainz: true,
            username: String::new(),
            acquire: true,
            discard_rating: 3,
            keep_rating: 4,
            days: 7,
            hour: 6,
            cooldown: 56,
            diversity: 3,
            forgotten_days: 60,
            forgotten_plays: 5,
            library_days: 90,
            library_plays: 3,
            obscurity: 35,
        }
    }
}

impl Config {
    pub fn artist_blacklisted(&self, artist: &str) -> bool {
        let blocked = |name: &str| {
            let name = norm(name);
            name == norm(PERMANENTLY_BLOCKED_ARTIST)
                || self
                    .artist_blacklist
                    .iter()
                    .any(|entry| norm(entry) == name)
        };
        blocked(artist) || artist.split([',', '&', ';']).any(blocked)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanRetry {
    pub misses: u8,
    pub retry_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: u64,
    pub mbid: String,
    pub artist_mbid: String,
    pub isrc: String,
    pub video: String,
    pub channel: String,
    pub deezer_artist: u64,
    pub deezer: String,
    pub deezer_album: u64,
    pub genre: String,
    pub local: String,
    pub remote: String,
    pub remote_album: String,
    pub art: String,
    pub plays: u32,
    pub last: i64,
    pub artist_favourite: bool,
    pub favourite: bool,
    #[serde(default)]
    pub rating: u8,
    #[serde(default)]
    pub temporary: bool,
    pub months: BTreeMap<String, u32>,
    pub effective: f64,
    pub sources: BTreeSet<String>,
    pub reasons: BTreeSet<String>,
    pub relevance: f64,
    pub rank: Option<u64>,
    pub listeners: Option<u64>,
    pub total_listens: Option<u64>,
    pub yt_album: String,
    pub fans: Option<u64>,
    pub score: f64,
    pub acquisition: String,
    pub job: Option<u64>,
    pub job_track: Option<usize>,
    pub matched_audio: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan_retry: Option<ScanRetry>,
}
pub fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
impl Song {
    pub fn label(&self) -> (String, String) {
        let mut t = norm(&self.title);
        for sep in [" - ", " (", " ["] {
            if let Some((base, edition)) = t.rsplit_once(sep)
                && edition.contains("remaster")
                && !edition.contains("live")
                && !edition.contains("remix")
            {
                t = base.to_owned();
                break;
            }
        }
        (norm(&self.artist), t)
    }
    pub fn owned(&self) -> bool {
        !self.local.is_empty() || !self.remote.is_empty()
    }
    pub fn matches(&self, b: &Self) -> bool {
        for (a, b) in [(&self.mbid, &b.mbid), (&self.isrc, &b.isrc)] {
            if !a.is_empty() && !b.is_empty() {
                return a.eq_ignore_ascii_case(b);
            }
        }
        if (!self.video.is_empty() && self.video == b.video)
            || (!self.deezer.is_empty() && self.deezer == b.deezer)
            || (!self.local.is_empty() && self.local == b.local)
            || (!self.remote.is_empty() && self.remote == b.remote)
        {
            return true;
        }
        if !self.artist_mbid.is_empty()
            && !b.artist_mbid.is_empty()
            && self.artist_mbid != b.artist_mbid
        {
            return false;
        }
        if self.deezer_artist > 0 && b.deezer_artist > 0 && self.deezer_artist != b.deezer_artist {
            return false;
        }
        if !self.channel.is_empty() && !b.channel.is_empty() && self.channel != b.channel {
            return false;
        }
        self.label() == b.label()
            && if self.duration > 0 && b.duration > 0 {
                self.duration.abs_diff(b.duration) <= 2
            } else {
                !self.album.is_empty() && norm(&self.album) == norm(&b.album)
            }
    }
    pub fn aliases(&self) -> Vec<String> {
        let mut keys = vec![];
        for (p, v) in [
            ("mb", &self.mbid),
            ("isrc", &self.isrc),
            ("yt", &self.video),
            ("dz", &self.deezer),
            ("local", &self.local),
            ("nd", &self.remote),
        ] {
            if !v.is_empty() {
                keys.push(if matches!(p, "mb" | "isrc") {
                    format!("{p}:{}", v.to_ascii_lowercase())
                } else {
                    format!("{p}:{v}")
                })
            }
        }
        let (a, t) = self.label();
        keys.push(format!("name:{a}\0{t}"));
        keys
    }
    pub fn absorb(&mut self, other: &Self) {
        macro_rules! fill {($($k:ident),*)=>{$(if self.$k.is_empty(){self.$k.clone_from(&other.$k);})*}}
        fill!(
            local,
            remote,
            remote_album,
            yt_album,
            album,
            art,
            mbid,
            artist_mbid,
            isrc,
            video,
            deezer,
            genre
        );
        if self.channel.is_empty() {
            self.channel.clone_from(&other.channel)
        }
        if self.deezer_album == 0 {
            self.deezer_album = other.deezer_album;
        }
        if self.deezer_artist == 0 {
            self.deezer_artist = other.deezer_artist;
        }
        if self.duration == 0 {
            self.duration = other.duration
        }
        self.plays = self.plays.max(other.plays);
        self.last = self.last.max(other.last);
        self.favourite |= other.favourite;
        self.sources.extend(other.sources.iter().cloned());
        self.reasons.extend(other.reasons.iter().cloned());
        self.relevance += other.relevance;
        self.rank = self.rank.or(other.rank);
        self.listeners = self.listeners.or(other.listeners);
        self.total_listens = self.total_listens.or(other.total_listens);
        self.fans = self.fans.or(other.fans);
    }
}
#[derive(Default, Clone)]
pub struct Pool {
    pub songs: Vec<Song>,
    pub(super) index: HashMap<String, Vec<usize>>,
}
impl Pool {
    pub fn find(&self, s: &Song) -> Option<usize> {
        s.aliases()
            .iter()
            .filter_map(|k| self.index.get(k))
            .flatten()
            .copied()
            .find(|&i| self.songs[i].matches(s))
    }
    pub fn insert(&mut self, s: Song) -> usize {
        let i = self.find(&s).unwrap_or(self.songs.len());
        for key in s.aliases() {
            let v = self.index.entry(key).or_default();
            if !v.contains(&i) {
                v.push(i)
            }
        }
        if i == self.songs.len() {
            self.songs.push(s)
        } else {
            self.songs[i].absorb(&s)
        }
        i
    }
}

pub fn decay(age: i64) -> f64 {
    0.5f64.powf(age.max(0) as f64 / (45. * DAY as f64))
}
pub fn month(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|d| d.format("%Y-%m").to_string())
        .unwrap_or_default()
}
pub struct Taste {
    pub artists: HashMap<String, f64>,
    genres: HashMap<String, f64>,
}
impl Taste {
    pub fn build(songs: &[Song], now: i64) -> Self {
        let mut counts = HashMap::<String, (usize, usize, f64)>::new();
        let mut genres = HashMap::new();
        for s in songs {
            let c = counts.entry(norm(&s.artist)).or_default();
            c.0 += usize::from(s.owned());
            c.1 += usize::from(s.favourite) + usize::from(s.artist_favourite);
            let effective = s.effective.max(if s.last > 0 {
                f64::from(s.plays).ln_1p() * decay(now - s.last)
            } else {
                0.
            });
            c.2 += effective;
            if !s.genre.is_empty() {
                *genres.entry(norm(&s.genre)).or_default() += effective + f64::from(s.favourite)
            }
        }
        Self {
            artists: counts
                .into_iter()
                .filter(|(k, _)| !k.is_empty())
                .map(|(k, (owned, fav, plays))| {
                    (
                        k,
                        (owned as f64).ln_1p() + 1.5 * (fav as f64).ln_1p() + 2. * plays.ln_1p(),
                    )
                })
                .collect(),
            genres,
        }
    }
    pub fn affinity(&self, s: &Song) -> f64 {
        self.artists
            .get(&norm(&s.artist))
            .copied()
            .unwrap_or_default()
            + self
                .genres
                .get(&norm(&s.genre))
                .copied()
                .unwrap_or_default()
                .ln_1p()
    }
}
#[derive(Default)]
pub struct History {
    pub recent: Pool,
    pub provider_engagement: HashMap<String, u32>,
    pub blocked: Pool,
    pub blocked_artists: BTreeSet<String>,
    pub liked_artists: BTreeSet<String>,
}
#[derive(Default, Serialize, Deserialize, Clone)]
pub struct Playlist {
    pub tracks: Vec<Song>,
    pub period: String,
}
pub fn generate(
    kind: Kind,
    pool: &Pool,
    taste: &Taste,
    history: &History,
    c: &Config,
    now: i64,
) -> Playlist {
    let mut months = BTreeMap::<String, u32>::new();
    let cutoff = month(now - 45 * DAY);
    for s in pool.songs.iter().filter(|s| s.owned()) {
        for (m, n) in &s.months {
            if m < &cutoff {
                *months.entry(m.clone()).or_default() += n
            }
        }
    }
    let period = months
        .keys()
        .nth((now.div_euclid(7 * DAY) as usize) % months.len().max(1))
        .cloned()
        .unwrap_or_default();
    let distributions = [
        |s: &Song| s.listeners,
        |s: &Song| s.rank,
        |s: &Song| s.total_listens,
        |s: &Song| s.fans,
    ]
    .map(|metric: fn(&Song) -> Option<u64>| {
        let mut v: Vec<_> = pool.songs.iter().filter_map(metric).collect();
        v.sort_unstable();
        v
    });
    let mut candidates = vec![];
    let size = c.sizes[kind.key()];
    let uncertain_listens: BTreeSet<_> = pool
        .songs
        .iter()
        .filter(|s| {
            s.plays > 0
                && s.mbid.is_empty()
                && s.isrc.is_empty()
                && s.duration == 0
                && s.album.is_empty()
        })
        .map(Song::label)
        .collect();
    for s in &pool.songs {
        if c.artist_blacklisted(&s.artist)
            || (kind.external() && uncertain_listens.contains(&s.label()))
            || history.blocked.find(s).is_some()
            || history.blocked_artists.contains(&norm(&s.artist))
            || history.recent.find(s).is_some()
        {
            continue;
        }
        let age = (now - s.last) / DAY;
        let affinity = taste.affinity(s)
            + if history.liked_artists.contains(&norm(&s.artist)) {
                3.
            } else {
                0.
            };
        let pop = [s.listeners, s.rank, s.total_listens, s.fans]
            .into_iter()
            .zip(&distributions)
            .find_map(|(x, d)| {
                let x = x?;
                Some(
                    (d.partition_point(|v| *v < x) + d.partition_point(|v| *v <= x)) as f64
                        / (2. * d.len() as f64),
                )
            });
        let familiar = taste.artists.get(&norm(&s.artist)).is_some_and(|v| *v > 0.);
        let relevant = affinity + s.relevance + (s.sources.len().saturating_sub(1) as f64);
        let (score, reason, group) = match kind {
            Kind::Forgotten
                if s.owned()
                    && s.last > 0
                    && age >= c.forgotten_days
                    && (s.plays >= c.forgotten_plays || (s.favourite && s.plays > 0)) =>
            {
                (
                    2. * f64::from(s.plays).ln_1p()
                        + 3. * f64::from(s.favourite)
                        + (age as f64 / 90.).min(3.),
                    format!("Played {} times, last heard {age} days ago.", s.plays),
                    0,
                )
            }
            Kind::Nostalgia if s.owned() && s.months.contains_key(&period) => (
                f64::from(s.months[&period]) / (1. + decay(now - s.last)),
                format!("Played {} times in {period}.", s.months[&period]),
                0,
            ),
            Kind::Library
                if s.owned()
                    && affinity > 0.
                    && (s.plays == 0
                        || (s.plays <= c.library_plays && s.last > 0 && age >= c.library_days)) =>
            {
                (
                    affinity / (1. + f64::from(s.plays)) + pop.unwrap_or(0.),
                    "Overlooked in your library, from an artist or genre you collect.".into(),
                    usize::from(pop.is_some_and(|p| p >= 0.7)),
                )
            }
            Kind::Weekly if s.plays == 0 && relevant > 0. => (
                relevant,
                if familiar {
                    "An unheard track from a familiar artist."
                } else {
                    "Related to your listening seeds."
                }
                .into(),
                if familiar {
                    0
                } else if s.sources.len() > 1 || s.relevance >= 1. {
                    1
                } else {
                    2
                },
            ),
            Kind::Gems if s.plays == 0 && relevant > 0. && pop.is_some_and(|p| p <= 0.65) => {
                let w = f64::from(c.obscurity) / 100.;
                (
                    (1. - w) * relevant / (1. + relevant) + w * (1. - pop.unwrap()),
                    "Lower popularity among recordings matched to your taste.".into(),
                    usize::from(familiar),
                )
            }
            _ => continue,
        };
        let mut track = s.clone();
        track.score = score;
        track.reasons.insert(reason);
        candidates.push((track, group));
    }
    candidates.sort_by(|(a, _), (b, _)| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.artist.cmp(&b.artist))
            .then_with(|| a.title.cmp(&b.title))
    });
    let quotas = match kind {
        Kind::Weekly => [size * 4 / 10, size * 4 / 10, size - size * 8 / 10],
        Kind::Gems => [size * 6 / 10, size - size * 6 / 10, 0],
        Kind::Library => [size * 7 / 10, size - size * 7 / 10, 0],
        _ => [size, 0, 0],
    };
    let mut tracks = vec![];
    let mut artists = HashMap::new();
    let mut groups = [0; 3];
    let mut used = BTreeSet::new();
    for quota in [true, false] {
        for (i, (s, g)) in candidates.iter().enumerate() {
            if tracks.len() == size {
                break;
            }
            let count = artists.entry(norm(&s.artist)).or_insert(0);
            if *count >= c.diversity || (quota && groups[*g] >= quotas[*g]) || !used.insert(i) {
                continue;
            }
            tracks.push(s.clone());
            *count += 1;
            groups[*g] += 1;
        }
    }
    Playlist {
        tracks,
        period: if kind == Kind::Nostalgia {
            period
        } else {
            String::new()
        },
    }
}
