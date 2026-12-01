# Audio Audit

Watch YouTube Music artists and official albums, then download missing tracks to your Navidrome library.

## Run

Docker Compose needs GitHub access to the [Aikyatchi crate](https://github.com/kouzan-org/aikyatchi). With an authenticated GitHub CLI:

```sh
AUDIO_AUDIT_GITHUB_TOKEN="$(gh auth token)" docker compose up -d --build
```

Open [Audio Audit](http://localhost:8080). Set `MUSIC_HOST_DIR` to your Navidrome library or use the default `./music`.

## Library Doctor

**Library** opens by default and counts the songs, tagged albums, and tagged artists in your music directory. Configure **Library Doctor**, choose **Analyze library**, then review how many songs and albums would change. **Optimize library** applies the reviewed plan and shows progress.

Doctor defaults to MP3 with automatic bitrate, the layout from **Settings → Downloads**, cover repair, and missing lyric lookup. Choose a bitrate for MP3, M4A, or Opus, or select FLAC or **Keep original format**. Doctor uses tags to sort songs and only replaces artwork with a larger image. It preserves existing lyrics and moves lyric sidecars with the audio.

Deduplication is off by default. When enabled, Doctor compares decoded audio and matching title and album tags. It moves extra copies into `.audio-audit-doctor-duplicates` inside the music directory, where you can recover them. A library file that has changed since analysis needs a fresh analysis.

## Use

- Add a YouTube Music artist or official album link. **Only download new songs** records the existing catalog on the first successful scan and downloads later additions.
- Open a watch to see its albums and tracks. If you delete a track that Audio Audit has recorded, use **Download** on its watch page to restore it.
- **Settings → Downloads** controls the format and folder layout for new downloads. The defaults are MP3 and `{artist}/{album}/{song}`.
- Cover and lyrics downloads are on by default. Audio Audit saves `cover.jpg` in album folders and looks for synced lyrics across YouTube Music, LRCLIB, NetEase Cloud Music, and Kugou, with authored YouTube captions as a last source for synced lyrics. It saves synced lyrics as `.lrc` beside the audio and falls back to `.txt` when it finds only plain lyrics. A later scan can add synced lyrics to a track that already has plain lyrics.
- Each watch shows the total songs and albums in its YouTube Music catalog. The default scan interval is six hours. Change `POLL_SECONDS` in Compose to adjust it.
