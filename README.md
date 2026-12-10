# kanade (奏)

Watch YouTube Music artists and official albums, then download missing tracks to your Navidrome library.

## Run

### Docker on Linux x64 or ARM64

Download `compose.release.yaml` from the [latest GitHub release](https://github.com/tensake/kanade/releases/latest). In the same directory, set `MUSIC_HOST_DIR` to your existing music library and `RECOVERY_MODE_ADMIN_PASSWORD` to a temporary password in `.env`. The image uses a private registry package. Use a GitHub personal access token (classic) with `read:packages` and access to the package.

```sh
docker login ghcr.io -u YOUR_GITHUB_USERNAME
docker compose -f compose.release.yaml pull
docker compose -f compose.release.yaml up -d
```

Enter the token at the Docker password prompt. Docker selects the image for your host, including Raspberry Pi models running a 64-bit OS. Open `http://localhost:8080` on the host or use your reverse proxy. For an existing deployment, pass `-p` with your previous Compose project name to retain the `watcher-data` volume. To pin a version, set `KANADE_IMAGE` in `.env` to the full image tag shown in its GitHub release notes.

### Standalone Linux or Windows executable

Choose the x64 or ARM64 archive for your OS from the [latest GitHub release](https://github.com/tensake/kanade/releases/latest). The Linux binary uses glibc 2.35 or newer and OpenSSL 3. Put `ffmpeg`, `ffprobe`, `yt-dlp`, and `node` on `PATH` for download and library tools. In the extracted directory, set `RECOVERY_MODE_ADMIN_PASSWORD` in `.env` for your first sign-in.

On Linux, run from the extracted directory. Point `MUSIC_DIR` to your existing music library if you have one.

```sh
export DATA_DIR="$PWD/data" MUSIC_DIR="$PWD/music" LISTEN_ADDR=127.0.0.1:8080
./kanade
```

On Windows, run from PowerShell in the extracted directory.

```powershell
$env:DATA_DIR = Join-Path $PWD 'data'
$env:MUSIC_DIR = Join-Path $PWD 'music'
$env:LISTEN_ADDR = '127.0.0.1:8080'
.\kanade.exe
```

Open `http://localhost:8080` in your browser.

### Build from source

```sh
docker compose up -d --build
```

Open [kanade](http://localhost:8080). Set `MUSIC_HOST_DIR` to your Navidrome library or use the default `./music`.
Set `YOUTUBE_API_KEY` to enable subscriber counts from the YouTube Data API. Artist watches also display the monthly audience and subscriber counts published on YouTube Music when available. Retrieved statistics are cached in SQLite for 30 days.

## Upgrading an existing installation

Stop the service and back up its data directory before upgrading. If your existing SQLite database uses the previous filename, create a copy named `kanade.sqlite3` in the same directory with SQLite’s `.backup` command. Start kanade with that data directory and sign in again. If you have a Doctor duplicates folder under its previous hidden name, rename it to `.kanade-doctor-duplicates` before restarting.

## Account and recovery

For the first sign-in, set `RECOVERY_MODE_ADMIN_PASSWORD` in your Compose `.env` file or directly in the container environment. When running the binary directly, it also reads this setting from a `.env` file in its working directory. Sign in as `admin` with that password and create your account in **Settings → Account**. The browser remembers your account for 30 days. The account name at the bottom of the sidebar opens these settings, where you can change your credentials or sign out. HTTP clients can also authenticate with HTTP Basic.

After creating the account, remove the recovery setting and restart the service. To recover access later, set a new recovery password, restart, and sign in as `admin` again. For an HTTPS deployment, set `SESSION_COOKIE_SECURE=true` if the reverse proxy does not provide `X-Forwarded-Proto: https`.

## Navidrome

In **Settings → Navidrome**, enter the server URL as reachable from the kanade process, the Navidrome username and password, and select **Test connection and save**. With both apps in the same Compose network, the server URL can use the Navidrome service name, for example `http://navidrome:4533`.

Both apps should index the same music files. kanade matches paths relative to its music directory, with a fallback for songs whose title, artist, and album identify a unique Navidrome track. Enable **Report Real Path** for the kanade player in Navidrome to distinguish tracks with identical tags. If those paths include a different root, enter the prefix in kanade settings. Rate or favourite matching songs from the player or from the controls on song rows. Select the current star rating again to clear it. kanade saves both changes to Navidrome. Reload the page to pick up ratings and favourites edited directly in Navidrome. Enable playback reporting to show kanade in Navidrome’s **Now Playing**. Navidrome’s saved connection credentials live in the kanade data directory.

## Library Doctor

**Library** opens by default with music totals and your watched artists and albums. In **Doctor**, choose **All** for the full library or select a watch to work on its downloaded tracks. **Run Doctor** on a watch opens Doctor with that watch selected. Analyze, review the proposed changes, then confirm optimization. You can reopen Doctor to see the latest run while kanade is running.

Doctor defaults to **Keep original format**, the layout from **Settings → Downloads**, cover repair, and missing lyric lookup. Select MP3, M4A, or Opus for automatic or manual bitrate, or select FLAC. Doctor uses tags to sort songs and only replaces artwork with a larger image. It preserves existing lyrics and moves lyric sidecars with the audio.

Deduplication is off by default. When enabled, Doctor compares decoded audio and matching title and album tags. It moves extra copies into `.kanade-doctor-duplicates` inside the music directory, where you can recover them. A library file that has changed since analysis needs a fresh analysis.

## Use

- In **Direct Download**, look up a YouTube song, YouTube Music artist, or official album link. Review the track list and select **Install** to download it with the previewed format, layout, and sidecar settings. The Downloads section shows progress and lets you cancel queued or active jobs. Direct downloads do not create a watch.

- Add a YouTube Music artist or official album link. **Only download new songs** records the existing catalog on the first successful scan and downloads later additions.
- Open a watch to see its albums and tracks. If you delete a track that kanade has recorded, use **Download** on its watch page to restore it.
- **Settings → Downloads** controls the format and folder layout for new downloads. The defaults are MP3 and `{artist}/{album}/{song}`.
- For age-restricted tracks, import a YouTube-only Netscape cookie file in **Settings → Downloads → YouTube cookies**, then retry the track from its watch. Follow the [yt-dlp YouTube cookie export guide](https://github.com/yt-dlp/yt-dlp/wiki/Extractors#exporting-youtube-cookies) for the export steps.
- Cover and lyrics downloads are on by default. kanade saves `cover.jpg` in album folders and looks for synced lyrics across YouTube Music, LRCLIB, NetEase Cloud Music, and Kugou, with authored YouTube captions as a last source for synced lyrics. It saves synced lyrics as `.lrc` beside the audio and falls back to `.txt` when it finds only plain lyrics. A later scan can add synced lyrics to a track that already has plain lyrics.
- Select **Edit → Rescan now** from the watchlist or a watch’s detail page to queue a scan immediately. A paused watch refreshes its catalog and stays paused.
- Each watch shows the total songs and albums in its YouTube Music catalog. Watches check for updates every 24 hours by default. Choose a preset or a custom interval when adding or editing a watch.

## Personalised recommendations

Open **Discover** for Discover Weekly, Hidden Gems, and the three Rediscover playlists. Generation runs in the background and requires a reachable Navidrome library. Check **Settings → Navidrome** if Discover reports a connection error. A new profile gets a first generation immediately, then refreshes on Mondays at 06:00 in the server’s local timezone. Compose defaults to UTC. Set `TZ` in `.env` to choose another timezone such as `Europe/London`. **Settings → Recommendations** controls the providers, schedule, playlist sizes, eligibility, cooldown and per-artist limit. **Regenerate** refreshes an individual playlist. Short playlists are expected with a small collection or limited history.

- **Discover Weekly** selects unheard recordings from familiar artists, related artists and song radio. **Hidden Gems** also requires a measured popularity signal. Both default to an eight-week recording cooldown.
- **Forgotten Favourites** brings back previously enjoyed library songs after 60 days. **Nostalgia** rotates through calendar months with dated listens and shows the selected month. **Discover from Library** selects unheard and infrequently played songs. All three use the existing library exclusively.
- **Similar Artists** loads when you open an artist watch. Artist pages link to related profiles and offer monitoring when a YouTube Music channel is identified. Results are cached for seven days.
- Use a track’s **Track actions** to reject a song or artist, request similar music, favourite a Navidrome song or acquire an unavailable recording. Provider credits and reasons appear alongside the tracks.

### Listening history and storage

kanade records its own player listens after half the track or four minutes of playback, whichever comes first. Navidrome supplies individual song counts, last-played dates and favourites. A count alone cannot identify the months when a song was heard. External clients can scrobble to the same ListenBrainz account for dated history.

Enter a public ListenBrainz username to import a recent two-week window and synchronise subsequent listens during generation. For older history, extract a ListenBrainz user export, open **Import historical listens**, and select the monthly JSONL files under its `listens` folder. Imports are batched and repeatable. After importing, regenerate the affected playlists. Eligibility reflects the history available to kanade. [ListenBrainz user exports](https://listenbrainz.readthedocs.io/en/latest/users/api/export.html)

The existing single-account installation stores settings, events, feedback and playlist generations in its SQLite database. Each Navidrome server and username has a separate recommendation profile. Recommendations use the Navidrome library and any listening history imported from ListenBrainz. Listening dates use real events, and the taste profile applies a 45-day half-life with logarithmic weights for collection size, favourites and plays.

### Providers, acquisition and sync

Deezer supplies related artists, catalogues, track ranks and fan counts. YouTube Music supplies song radio and artist information through the existing Rust client. ListenBrainz supplies artist radio and recording listener counts. MusicBrainz resolves artist and recording identifiers. Enabled providers receive the seed metadata needed for their lookups. Rate-limited or unavailable providers can reduce the number of suggestions. Popularity lookups are batched or populated progressively and cached. Unknown popularity is ineligible for Hidden Gems.

Discover links tracks already indexed by Navidrome. For new recommendation profiles, eligible missing tracks are downloaded into the shared music folder under **kanade Trials**. Turn this off in **Settings → Recommendations**. kanade uses exact recording matches and leaves ambiguous results available for review. Enable **Report Real Path** for the kanade player in Navidrome so kanade can verify trial files. Navidrome playlists are saved for the connected user and updated in place as tracks are indexed.

When a playlist is regenerated, kanade reads its Navidrome ratings and favourites. By default, it removes its own temporary downloads rated 1–3 stars and promotes tracks rated 4–5 stars or favourited. Unrated trials remain temporary. Adjust the thresholds in **Settings → Recommendations**. Promotion moves the tagged recording into the normal download layout. Keep Navidrome’s default persistent track IDs enabled so a scan preserves ratings, favourites and playlist links when files move. Existing library files stay in place. Repeated low ratings on distinct tracks from the same artist reduce recommendations for that artist.

The ranking rules and recording matching live in `src/recommendations/model.rs`, provider capabilities in `providers.rs`, and scheduling and reconciliation in `mod.rs`. A single worker and the existing data-directory process lock serialize generations. SQLite retains the previous generation until its replacement commits. Provider credits, scores, reasons, explicit feedback and matched listening events remain available for engagement analysis. An unplayed recommendation incurs no negative feedback.
