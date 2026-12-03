# Librarian

Watch YouTube Music artists and official albums, then download missing tracks to your Navidrome library.

## Run

Docker Compose needs GitHub access to the [Aikyatchi crate](https://github.com/kouzan-org/aikyatchi). With an authenticated GitHub CLI:

```sh
AUDIO_AUDIT_GITHUB_TOKEN="$(gh auth token)" docker compose up -d --build
```

Open [Librarian](http://localhost:8080). Set `MUSIC_HOST_DIR` to your Navidrome library or use the default `./music`.
Set `YOUTUBE_API_KEY` to enable subscriber counts from the YouTube Data API. Artist watches also display the monthly audience and subscriber counts published on YouTube Music when available. Retrieved statistics are cached in SQLite for 30 days.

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
- Each watch shows the total songs and albums in its YouTube Music catalog. Watches check for updates every 24 hours by default. Choose a preset or a custom interval when adding or editing a watch.
