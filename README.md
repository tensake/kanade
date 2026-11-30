# Audio Audit

Watch YouTube Music artists and official albums, then download missing tracks to your Navidrome library.

## Run

Docker Compose needs GitHub access to the [Aikyatchi crate](https://github.com/kouzan-org/aikyatchi). With an authenticated GitHub CLI:

```sh
AUDIO_AUDIT_GITHUB_TOKEN="$(gh auth token)" docker compose up -d --build
```

Open [Audio Audit](http://localhost:8080). Set `MUSIC_HOST_DIR` to your Navidrome library or use the default `./music`.

## Use

- Add a YouTube Music artist or official album link. **Only download new songs** records the existing catalog on the first successful scan and downloads later additions.
- Open a watch to see its albums and tracks. If you delete a track that Audio Audit has recorded, use **Download** on its watch page to restore it.
- **Settings → Downloads** controls the format and folder layout for new downloads. The defaults are MP3 and `{artist}/{album}/{song}`.
- Cover and lyrics downloads are on by default. Audio Audit saves `cover.jpg` in album folders and a matching `.lrc` beside the audio. Plain lyrics use `.txt`. Lyrics come from YouTube Music or an exact LRCLIB match.
- Each watch shows the total songs and albums in its YouTube Music catalog. The default scan interval is six hours. Change `POLL_SECONDS` in Compose to adjust it.
