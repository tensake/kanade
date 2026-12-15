<p align="center">
  <img src="src/web/assets/kanade.svg" width="80" alt="奏">
</p>
<h1 align="center">kanade</h1>
<p align="center">
  <strong>Catch the next release. Rediscover an old favourite.</strong><br>
  A self-hosted music companion for <a href="https://www.navidrome.org/">Navidrome</a>.
</p>
<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/guide.md#connect-navidrome">Connect Navidrome</a> ·
  <a href="docs/guide.md#discover">Discover</a> ·
  <a href="docs/setup.md">Server setup</a>
</p>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/images/library.png">
  <img src="docs/images/showcase.gif" width="100%" alt="Browsing twelve albums in kanade, opening After the Rain, playing Last Train to the Sea and skipping to 雨あがり. The player stays open while browsing the library.">
</picture>

Follow an artist on YouTube Music and kanade can download their next single
straight into the folder Navidrome scans. Already have the back catalogue?
Choose **Only download new songs** to start with their next release.

- **Find something to play.** Discover Weekly suggests unheard tracks.
  Nostalgia brings back the songs you played in a particular month.
- **Listen while you browse.** Search your collection, queue an album and
  save ratings and favourites to Navidrome from the player.
- **Tidy your library.** Preview folder changes, repair cover art, find
  synced lyrics and set aside duplicates with [Doctor](docs/guide.md#library-doctor).

## Quick start

Build the current version with Docker Compose:

```sh
git clone https://github.com/tensake/kanade.git
cd kanade
cp .env.example .env
```

In `.env`, set `RECOVERY_MODE_ADMIN_PASSWORD` to a temporary password.
Point `MUSIC_HOST_DIR` at your Navidrome music folder, or keep `./music`
to try a separate library.

```sh
docker compose up -d --build
```

Open **[localhost:8080](http://localhost:8080)**. Sign in as `admin` and
create your account under **Settings → Account**. Clear the recovery
password in `.env`, then run `docker compose up -d` again.

Next, [connect Navidrome](docs/guide.md#connect-navidrome) or
[add your first watch](docs/guide.md#follow-an-artist-or-album).

---

[Linux & Windows](docs/setup.md#native-builds) ·
[Upgrading from Audio Audit](docs/setup.md#upgrading-from-audio-audit) ·
[Listening guide](docs/guide.md)
