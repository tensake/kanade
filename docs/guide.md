# Listening with kanade

[README](../README.md) · [Server setup](setup.md) · [Discover](#discover) · [Library Doctor](#library-doctor)

## Connect Navidrome

kanade can play local files and watch releases on its own. Connect Navidrome
to sync ratings, favourites and playlists, and to generate recommendations.

1. Point both apps at the same music files. Their paths inside the containers
   can differ.
2. Open **Settings → Navidrome**. Enter a server URL reachable **from kanade**
   and your Navidrome credentials. If both services share a Docker network,
   the URL might be `http://navidrome:4533`. Inside a container, `localhost`
   refers to that container.
3. Select **Test connection and save**. For playback reporting, enable
   **Show kanade playback in Navidrome’s Now Playing**.
4. In Navidrome, enable **Report Real Path** for the kanade player. If
   Navidrome reports `/library/Artist/Album/Song.mp3` and kanade sees
   `/music/Artist/Album/Song.mp3`, enter `/library` as the **Navidrome path
   prefix** in kanade.

Matching uses relative paths, then a unique combination of title, artist
and album. Real paths distinguish recordings with identical tags and let
kanade verify temporary downloads.

## Follow an artist or album

Open **Watchlist** and paste a YouTube Music artist handle URL, channel
link or official album link. Pick a scan interval and select **Add watch**.
The default is once every 24 hours.

| What you want | What to do |
| --- | --- |
| Only future releases | Check **Only download new songs**. The first successful scan records the existing catalogue without downloading it. |
| Missing songs from the current catalogue too | Leave that box unchecked. Review the download format and folder layout first. |
| A fresh catalogue | Choose **Edit → Rescan now**. A paused watch stays paused. |
| A previously downloaded track you deleted | Open the watch and select **Download** on that track. |
| A one-off download | Open **Direct Download**, paste a song, artist or album link, review the tracks and select **Install**. This creates no watch. |

The **Downloads** section shows progress and lets you cancel queued or
active jobs. On an artist page, **Similar Artists** links to related
profiles. You can watch a profile when kanade finds its YouTube Music channel.

Spotify and SoundCloud artist, album and song links can be looked up from
**Direct Download**. Choose a YouTube Music match, search by name, or use
the offered source fallback. For watches, use an artist or album link;
individual songs are one-off downloads. Without a close YouTube Music
match, a SoundCloud link may go directly to its download preview.

### Formats, covers and lyrics

Under **Settings → Downloads**, choose Original, MP3, M4A, Opus or FLAC.
New installations default to Original and `{artist}/{album}/{song}`.
Original keeps the best supported audio stream without re-encoding it;
it may repackage the stream in an audio-only container. Existing format
choices are preserved. With covers and lyrics
enabled, an album folder might look like this:

```text
Aoi Minato/
└── After the Rain/
    ├── cover.jpg
    ├── Last Train to the Sea.mp3
    └── Last Train to the Sea.lrc
```

kanade looks for synced lyrics on YouTube Music, LRCLIB, NetEase Cloud Music
and Kugou, then checks authored YouTube captions. Plain lyrics go in `.txt`
files. A later scan can add synced `.lrc` lyrics alongside them.

For a track that requires sign-in, import a YouTube-only Netscape cookie
file under **Settings → Downloads → YouTube cookies** and retry the track.
See the [yt-dlp export instructions](https://github.com/yt-dlp/yt-dlp/wiki/Extractors#exporting-youtube-cookies).

## Playback

Search for a song, artist or album at the top of the page. Select a track’s
cover to play it. The floating player keeps the queue as you browse.
For a matched Navidrome track, use the heart or stars on a song row or in
the player. Select the same star again to clear your rating. Reload the
page to see changes made directly in Navidrome.

## Discover

Each Navidrome server and username gets its own recommendation profile.
The first generation runs in the background after you connect. By default,
playlists refresh on Mondays at 06:00 in the server’s time zone (UTC in
Compose). Open **Settings → Recommendations** to change the schedule,
choose providers, adjust the track count or **Regenerate** one playlist.

| Playlist | What you’ll hear |
| --- | --- |
| Discover Weekly | Unheard tracks from familiar artists, related artists and song radio. |
| Hidden Gems | Less prominent recordings with a measurable popularity signal. |
| Forgotten Favourites | Songs you haven’t heard in 60 days. By default, five plays qualify a song, or just one if it’s a favourite. |
| Nostalgia | Music you played in a specific month, based on dated listens. |
| Discover from Library | Unheard or rarely played songs you already own. |

The first two playlists have an eight-week recording cooldown by default.
The other three draw only from your library. **Track actions** lets you
reject a song or artist, ask for more like it, or acquire a missing track.
Skipping a recommendation without playing it doesn’t count against it.

### Temporary tracks and ratings

New profiles default to **Download missing recommendations as temporary
tracks**. Turn this off under **Settings → Recommendations → Schedule**
if you want to review suggestions before downloading. kanade puts verified
matches in `kanade Trials` under your music folder and leaves ambiguous
matches for review. It updates your Navidrome playlists as tracks are indexed.

On regeneration, the default rules apply to **kanade’s temporary downloads**:

| Navidrome feedback | Result |
| --- | --- |
| Favourite or 4–5 stars | Move the track into your normal download layout. Favourites take precedence. |
| 1–3 stars | Remove the temporary copy. |
| Unrated | Leave it in `kanade Trials`. |

Change the thresholds under **Navidrome ratings**. Keep Navidrome’s
persistent track IDs enabled so a rescan preserves ratings, favourites and
playlist links after a move. Existing library files stay in place.

### Listening history

kanade records a listen after half the track or four minutes, whichever
comes first. Navidrome supplies favourites, play counts and last-played
dates. A count alone can’t tell Nostalgia which months you heard a song.

For dated listens from other players, scrobble to ListenBrainz. Enter your
public username under **Settings → Recommendations** to import the last two
weeks and sync subsequent listens during generation. For older history:

1. Extract a [ListenBrainz user export](https://listenbrainz.readthedocs.io/en/latest/users/api/export.html).
2. Open **Import historical listens** and pick monthly `.jsonl` files from
   the `listens` folder. Importing the same month again skips existing events.
3. Regenerate the affected playlists.

### Why is a playlist short?

Check the connection and generation status in Settings. Small libraries,
limited history, per-artist limits and cooldowns can leave fewer eligible
tracks. Hidden Gems skips recordings with unknown popularity.

Enabled providers receive the seed metadata needed for lookups. Deezer
supplies catalogues and rankings, YouTube Music supplies song radio,
ListenBrainz supplies radio and listener counts, and MusicBrainz resolves
identifiers. An unavailable or rate-limited provider can reduce the results.

## Library Doctor

Open **Doctor → All** to inspect the whole library, or select **Run Doctor**
on a watch to limit the analysis to its downloads.

1. Choose the layout and format. The defaults keep the original format,
   use your download layout, repair covers and look for missing lyrics.
2. Select **Analyze library** or **Analyze downloaded songs**. Review the
   proposed changes and files to quarantine. If you change the options or
   a file changes on disk, analyse again.
3. Select **Optimize library** or **Optimize downloaded songs** to apply
   the plan. Reopen Doctor to see the latest run while kanade is running.

Doctor sorts by tags, replaces artwork only with a larger image and moves
existing lyric files with the audio. MP3, M4A and Opus support automatic
or manual bitrates. FLAC is also available.

Deduplication is off by default. When enabled, Doctor compares decoded
audio and matching title and album tags. It moves extra copies to
`.kanade-doctor-duplicates` inside the music folder. To restore a copy,
move it back out of that folder.
