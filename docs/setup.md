# Running kanade

[README](../README.md) · [Listening guide](guide.md) · [Upgrading from Audio Audit](#upgrading-from-audio-audit)

## Docker Compose

Build from the current checkout for the player and Discover features shown
in the README. The [v0.4.2 downloads](https://github.com/tensake/kanade/releases/tag/v0.4.2)
are **Audio Audit**, the earlier version of this project.

```sh
git clone https://github.com/tensake/kanade.git
cd kanade
cp .env.example .env
```

Edit `.env` before starting. Set `RECOVERY_MODE_ADMIN_PASSWORD` to a unique
temporary password. Set `MUSIC_HOST_DIR` to the absolute path of your music
folder, or leave `./music` to try kanade with a separate library.

```sh
docker compose up -d --build
docker compose ps
```

Compose binds the web interface to [localhost:8080](http://localhost:8080)
on the host. The container sees your music at `/music` and keeps its database
in the `watcher-data` volume mounted at `/data`. It needs write access to
both locations to download and organise music.

### First sign-in

1. Sign in as `admin` with the recovery password. On a new installation
   kanade takes you to **Settings → Account**.
2. Choose your username, enter the recovery password again and set a new
   password of at least 12 characters. Select **Save changes**.
3. Clear `RECOVERY_MODE_ADMIN_PASSWORD` in `.env` and run `docker compose up -d`
   to apply the change. For a native build, restart the process.

kanade has one account. Browser sessions last 30 days. Click your name at
the bottom of the sidebar to change credentials or sign out. HTTP clients
can use Basic authentication. To recover access, set a new recovery password,
recreate the container, then repeat the steps above.

### Configuration

| Setting | What it controls |
| --- | --- |
| `MUSIC_HOST_DIR` | Host directory mounted at `/music` by Compose. Default: `./music`. |
| `TZ` | Server time zone for playlist refreshes. Compose defaults to `UTC`. |
| `YOUTUBE_API_KEY` | Optional YouTube Data API key for subscriber counts. Public YouTube Music statistics are also used when available and cached for 30 days. |
| `SESSION_COOKIE_SECURE` | Set to `true` behind HTTPS if the proxy doesn't supply `X-Forwarded-Proto: https`. |

For remote access, put an HTTPS reverse proxy in front of the local port.
Preserve the original `Host` header. `GET /health` checks whether the
server is responding.

### Prebuilt images

For a release that publishes a `ghcr.io/tensake/kanade` image, use the
`compose.release.yaml` attached to that release. Set `KANADE_IMAGE` to
the full image tag in its notes to pin a version. For a private package,
sign in with a GitHub account that has package access and use a classic
token with `read:packages` at the password prompt.

```sh
docker login ghcr.io -u YOUR_GITHUB_USERNAME
docker compose -f compose.release.yaml pull
docker compose -f compose.release.yaml up -d
```

Use `-f compose.release.yaml` for subsequent Compose commands too.
Docker selects the Linux x64 or ARM64 image, including on a 64-bit Raspberry Pi.

## Native builds

Use a current stable Rust toolchain and a C compiler. On Debian or Ubuntu,
install `build-essential`, `pkg-config` and `libssl-dev`. Put `ffmpeg`,
`ffprobe`, `yt-dlp` and `node` on `PATH` for downloads and library tools.
From the repository root:

```sh
cargo build --locked --profile compact
```

The executable reads **only the recovery password** from `.env` in its
working directory. Set the other variables in your shell. `DATA_DIR` and
`MUSIC_DIR` default to `/data` and `/music`; the default listener is
`0.0.0.0:8080`. These examples keep the listener local.

**Linux**

```sh
export DATA_DIR="$PWD/data" MUSIC_DIR="$PWD/music" LISTEN_ADDR=127.0.0.1:8080
./target/compact/kanade
```

**Windows PowerShell**

```powershell
$env:DATA_DIR = Join-Path $PWD 'data'
$env:MUSIC_DIR = Join-Path $PWD 'music'
$env:LISTEN_ADDR = '127.0.0.1:8080'
.\target\compact\kanade.exe
```

For a prebuilt kanade archive, use `./kanade` or `.\kanade.exe` from the
extracted folder instead. Linux release binaries target glibc 2.35+ and
OpenSSL 3. Follow [first sign-in](#first-sign-in), then
[connect Navidrome](guide.md#connect-navidrome).

## Upgrading from Audio Audit

1. Stop Audio Audit. Back up the **whole data directory** and your music
   before upgrading. For Compose, note your previous project name with
   `docker compose ls` and keep the `watcher-data` volume.
2. On first start, kanade copies `audio-audit.sqlite3` into
   `kanade.sqlite3` if a kanade database does not already exist. For older
   installations, it can copy `release-watch.sqlite3` instead; if both
   legacy files exist, it uses `audio-audit.sqlite3`. It leaves the
   legacy databases in place and never overwrites an existing kanade database.

3. If present, rename `.audio-audit-doctor-duplicates` in the music
   directory to `.kanade-doctor-duplicates`. Keep the same music mount so
   recorded file paths continue to work.
4. Start the new build and sign in again. For Compose, run
   `docker compose -p PREVIOUS_PROJECT_NAME up -d --build` and keep using
   that project name. Verify your watches and library totals before
   removing the backup.

The data directory also contains connection details and any imported
cookies. Keep backups private. For later source updates, back up the data,
pull the new revision and rebuild with the same project name and mounts.
