# Librarian

Watch YouTube Music artists and official albums, then download missing tracks to your Navidrome library.

## Run

### Docker on Linux x64 or ARM64

Download `compose.release.yaml` from the [latest GitHub release](https://github.com/tensake/audio-audit/releases/latest). In the same directory, set `MUSIC_HOST_DIR` to your existing music library and `RECOVERY_MODE_ADMIN_PASSWORD` to a temporary password in `.env`. The image uses a private registry package. Use a GitHub personal access token (classic) with `read:packages` and access to the package.

```sh
docker login ghcr.io -u YOUR_GITHUB_USERNAME
docker compose -f compose.release.yaml pull
docker compose -f compose.release.yaml up -d
```

Enter the token at the Docker password prompt. Docker selects the image for your host, including Raspberry Pi models running a 64-bit OS. Open `http://localhost:8080` on the host or use your reverse proxy. For an existing deployment, run Compose from the same project directory or use the same project name to retain the `watcher-data` volume. To pin a version, set `AUDIO_AUDIT_IMAGE` in `.env` to the full image tag shown in its GitHub release notes.

### Standalone Linux or Windows executable

Choose the x64 or ARM64 archive for your OS from the [latest GitHub release](https://github.com/tensake/audio-audit/releases/latest). The Linux binary uses glibc 2.35 or newer and OpenSSL 3. Put `ffmpeg`, `ffprobe`, `yt-dlp`, and `node` on `PATH` for download and library tools. In the extracted directory, set `RECOVERY_MODE_ADMIN_PASSWORD` in `.env` for your first sign-in.

On Linux, run from the extracted directory. Point `MUSIC_DIR` to your existing music library if you have one.

```sh
export DATA_DIR="$PWD/data" MUSIC_DIR="$PWD/music" LISTEN_ADDR=127.0.0.1:8080
./audio-audit
```

On Windows, run from PowerShell in the extracted directory.

```powershell
$env:DATA_DIR = Join-Path $PWD 'data'
$env:MUSIC_DIR = Join-Path $PWD 'music'
$env:LISTEN_ADDR = '127.0.0.1:8080'
.\audio-audit.exe
```

Open `http://localhost:8080` in your browser.

### Build from source

```sh
docker compose up -d --build
```

Open [Librarian](http://localhost:8080). Set `MUSIC_HOST_DIR` to your Navidrome library or use the default `./music`.
Set `YOUTUBE_API_KEY` to enable subscriber counts from the YouTube Data API. Artist watches also display the monthly audience and subscriber counts published on YouTube Music when available. Retrieved statistics are cached in SQLite for 30 days.

## Account and recovery

For the first sign-in, set `RECOVERY_MODE_ADMIN_PASSWORD` in your Compose `.env` file or directly in the container environment. When running the binary directly, it also reads this setting from a `.env` file in its working directory. Sign in as `admin` with that password and create your account in **Settings → Account**. The browser remembers your account for 30 days. The account name at the bottom of the sidebar opens these settings, where you can change your credentials or sign out. HTTP clients can also authenticate with HTTP Basic.

After creating the account, remove the recovery setting and restart the service. To recover access later, set a new recovery password, restart, and sign in as `admin` again. For an HTTPS deployment, set `SESSION_COOKIE_SECURE=true` if the reverse proxy does not provide `X-Forwarded-Proto: https`.

## Navidrome

In **Settings → Navidrome**, enter the server URL as reachable from the Audio Audit process, the Navidrome username and password, and select **Test connection and save**. With both apps in the same Compose network, the server URL can use the Navidrome service name, for example `http://navidrome:4533`.

Both apps should index the same music files. Audio Audit matches paths relative to its music directory, with a fallback for songs whose title, artist, and album identify a unique Navidrome track. Enable **Report Real Path** for the Audio Audit player in Navidrome to distinguish tracks with identical tags. If those paths include a different root, enter the prefix in Audio Audit settings. Rate or favourite matching songs from the player or from the controls on song rows. Select the current star rating again to clear it. Audio Audit saves both changes to Navidrome. Reload the page to pick up ratings and favourites edited directly in Navidrome. Enable playback reporting to show Audio Audit in Navidrome’s **Now Playing**. Navidrome’s saved connection credentials live in the Audio Audit data directory.

## Library Doctor

**Library** opens by default with music totals and your watched artists and albums. In **Doctor**, choose **All** for the full library or select a watch to work on its downloaded tracks. **Run Doctor** on a watch opens Doctor with that watch selected. Analyze, review the proposed changes, then confirm optimization. You can reopen Doctor to see the latest run while Librarian is running.

Doctor defaults to **Keep original format**, the layout from **Settings → Downloads**, cover repair, and missing lyric lookup. Select MP3, M4A, or Opus for automatic or manual bitrate, or select FLAC. Doctor uses tags to sort songs and only replaces artwork with a larger image. It preserves existing lyrics and moves lyric sidecars with the audio.

Deduplication is off by default. When enabled, Doctor compares decoded audio and matching title and album tags. It moves extra copies into `.audio-audit-doctor-duplicates` inside the music directory, where you can recover them. A library file that has changed since analysis needs a fresh analysis.

## Use

- In **Direct Download**, look up a YouTube song, YouTube Music artist, or official album link. Review the track list and select **Install** to download it with the previewed format, layout, and sidecar settings. The Downloads section shows progress and lets you cancel queued or active jobs. Direct downloads do not create a watch.

- Add a YouTube Music artist or official album link. **Only download new songs** records the existing catalog on the first successful scan and downloads later additions.
- Open a watch to see its albums and tracks. If you delete a track that Librarian has recorded, use **Download** on its watch page to restore it.
- **Settings → Downloads** controls the format and folder layout for new downloads. The defaults are MP3 and `{artist}/{album}/{song}`.
- For age-restricted tracks, import a YouTube-only Netscape cookie file in **Settings → Downloads → YouTube cookies**, then retry the track from its watch. Follow the [yt-dlp YouTube cookie export guide](https://github.com/yt-dlp/yt-dlp/wiki/Extractors#exporting-youtube-cookies) for the export steps.
- Cover and lyrics downloads are on by default. Librarian saves `cover.jpg` in album folders and looks for synced lyrics across YouTube Music, LRCLIB, NetEase Cloud Music, and Kugou, with authored YouTube captions as a last source for synced lyrics. It saves synced lyrics as `.lrc` beside the audio and falls back to `.txt` when it finds only plain lyrics. A later scan can add synced lyrics to a track that already has plain lyrics.
- Select **Edit → Rescan now** from the watchlist or a watch’s detail page to queue a scan immediately. A paused watch refreshes its catalog and stays paused.
- Each watch shows the total songs and albums in its YouTube Music catalog. Watches check for updates every 24 hours by default. Choose a preset or a custom interval when adding or editing a watch.
