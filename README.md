<div align="center">
  <img src="assets/app.png" width="88" alt="Video Player icon" />
  <h1>Video Player</h1>
  <p><strong>An Infuse-style video player for Windows and macOS</strong> — built with Rust, <a href="https://gpui.rs">GPUI</a>, and libmpv.</p>

  <p>
    <a href="https://github.com/VladyslavSan/VideoPlayer/actions/workflows/checks.yml"><img src="https://github.com/VladyslavSan/VideoPlayer/actions/workflows/checks.yml/badge.svg" alt="Checks" /></a>
    <a href="https://github.com/VladyslavSan/VideoPlayer/releases"><img src="https://img.shields.io/github/v/release/VladyslavSan/VideoPlayer?label=release" alt="Latest release" /></a>
    <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS-blue" alt="Windows and macOS" />
    <img src="https://img.shields.io/badge/built%20with-Rust%20%C2%B7%20GPUI%20%C2%B7%20libmpv-informational" alt="Rust, GPUI, libmpv" />
  </p>

  <p>
    <a href="#download">Download</a> ·
    <a href="#highlights">Highlights</a> ·
    <a href="#screenshots">Screenshots</a> ·
    <a href="#features">Features</a> ·
    <a href="#keyboard-shortcuts">Shortcuts</a> ·
    <a href="#building-from-source">Building</a>
  </p>

  <br />

  <img src="docs/demo.gif" width="900" alt="Video Player walkthrough: Home, Movie Details, Direct Playback with Skip Intro, Audio & Subtitles panel, and Radarr Choose Release" />
</div>

---

## Highlights

| | |
| --- | --- |
| **Hardware-decoded HDR** | Video renders natively underneath GPUI's UI (DirectComposition on Windows, OpenGL/VideoToolbox beneath Metal on macOS), preserving hardware decoding and HDR output. |
| **Jellyfin & local library** | Browse multiple Jellyfin servers and local folders side by side with instant disk caching, live watched-state sync, offline progress queueing, and `.local` address memory. |
| **Built-in Sonarr & Radarr** | Track missing seasons, inspect and grab specific releases with quality/seeder details, monitor active downloads, and add new shows or movies directly from search. |
| **Thoughtful playback** | Floating controls, seek-bar hover previews, chapter & segment markers, **Skip Intro**, **Up next** auto-play, per-show track memory, customizable shortcuts, and OS media controls. |

## Screenshots

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/home.png" alt="Home screen showing Continue Watching, Latest Movies, and Latest TV Shows" />
      <br />
      <sub><strong>Home</strong> — Continue Watching, latest additions, and live sidebar counts</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/details.png" alt="Movie details page for Solaris Drift with 4K HDR metadata" />
      <br />
      <sub><strong>Details</strong> — Artwork backdrop, ratings, overview, stream specs, and release actions</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/player.png" alt="Video playback with floating control bar, intro marker, subtitle, and Skip Intro button" />
      <br />
      <sub><strong>Player</strong> — Direct playback, timeline segments, subtitles, and Skip Intro</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/arr.png" alt="Radarr Choose Release panel showing indexed releases, quality, and seeders" />
      <br />
      <sub><strong>Sonarr &amp; Radarr</strong> — Interactive release search, filtering, and safe replacement</sub>
    </td>
  </tr>
</table>

---

## Download

Grab the latest build from [Releases](../../releases):

- **Windows (x64):** unzip anywhere and run `video-player.exe` (keep `libmpv-2.dll` next to it).
- **macOS (Apple Silicon, macOS 11+):** unzip and move **Video Player** to Applications. The app isn't notarized by Apple, so on first launch right-click it and choose **Open** (or run `xattr -dr com.apple.quarantine "/Applications/Video Player.app"`).

### Install from source (Windows)

```powershell
powershell -ExecutionPolicy Bypass -File scripts\install.ps1
```

Builds a release binary, installs it to `%LOCALAPPDATA%\Programs\VideoPlayer`, and adds a **Video Player** Start Menu shortcut. Re-run to update (even while the app is open; the new version starts next time). Use `-Uninstall` to remove the app while keeping your library and settings.

---

## Features

### Player

- A floating control bar appears on deliberate mouse movement (about 40 px within half a second) and hides with the pointer during playback. Subtitles shift upward while the bar is visible so controls never cover them.
- The **Audio & Subtitles** panel exposes audio tracks, subtitle tracks (including external Jellyfin subtitles), playback speed, subtitle size, subtitle delay, sound filter, and streaming quality. Volume is remembered between videos.
- Timeline segments highlight chapters, intros, recaps, and credits. Hovering shows the timestamp, chapter name, and a live preview thumbnail captured by a background player session (one per 10 seconds, cleaned up on close; disabled for transcoded Jellyfin streams).
- For TV shows, the bar adds **Next episode** and a season-by-season **Episodes** list. An **Up next** card counts down when credits start (or the episode ends) while staying in fullscreen; **Watch credits** dismisses it.
- **Skip Intro** uses Jellyfin media segments (Jellyfin 10.10+ with a detection plugin such as Intro Skipper), falls back to [TheIntroDB](https://theintrodb.org) and [IntroDB](https://introdb.app) (sending only TVDB/TMDB/IMDb IDs, season/episode numbers, and runtime), and finally chapter names like "Opening" or "Credits".
- Audio and subtitle choices are remembered per show and globally (including "subtitles off").
- Integrates with system media controls (Windows media flyout, macOS Now Playing) with title, artwork, play/pause, timeline scrubbing, and episode skip. Disable **Settings → Playback → Next and previous switch episodes** to keep headphone skip buttons from changing episodes.

### Jellyfin & Local Library

Open **Settings → Library → Add Server** to sign in to one or more Jellyfin servers (or the same server under different accounts). Servers responding to network discovery appear automatically; otherwise enter an address (`192.168.1.10:8096`, a full `https://` URL, or a link copied from Jellyfin's web app).

- **Secure credentials:** Your password is never stored. Access tokens live in Windows Credential Manager or the macOS Keychain; `library.db` keeps only the server URL and username. **Sign Out** revokes the token on the server and deletes it locally.
- **Direct play & transcoding:** Direct-plays by default so HDR and hardware decoding stay intact. Pick a streaming quality (40 down to 1.5 Mbps) per server or live inside the player to transcode to HLS (text subtitles are fetched separately; picture-based subtitles like PGS aren't available while transcoded).
- **Live & resilient sync:** Watched state and resume points update in real time over WebSocket, and pausing for over 2 minutes lets go of the session so watching on another device never gets overwritten. If the connection drops, buffered video keeps playing, pauses cleanly with *"Reconnecting…"*, and queues watched/progress updates to disk across restarts. `.local` hosts remember their last resolved IP in `addresses.json` when DNS hiccups.
- **Fast browsing:** The Jellyfin catalog is cached on disk for instant startup and offline browsing. Grids virtualize off-screen rows. Supports arrow-key navigation with `Enter`/`Esc`, horizontal wheel/trackpad scrolling, `Ctrl+F`/`⌘F` search, right-click watched/unwatched menus on items/seasons/shows, and background local folder scanning (`Title (Year)`, `Show.S01E02`, `Show - 1x02`, `Show/Season 1/...`).

Library data lives in `%LOCALAPPDATA%\VideoPlayer` (Windows) and `~/Library/Application Support/VideoPlayer` (macOS).

### Sonarr & Radarr

Each Jellyfin server can connect its own Sonarr and Radarr under **Settings → Library → Set Up**. Addresses pre-fill from the server host (ports `8989` / `7878`); any full URL works, including `https://` and reverse-proxy paths. API keys live in the system credential store, are sent only in `X-Api-Key`, and are removed on sign-out.

- **Missing episodes & downloads:** Shows display missing aired episodes per season alongside the next air date and a **Download** button that monitors the season and starts a search.
- **Versions & Search Releases:** Downloaded seasons and movies add a dedicated **Versions** button showing **Current**, **On disk**, and **Removed** versions with **Switch** (importing again from your download client without re-downloading or searching indexers). **Search Releases** stays focused on interactive indexer search with quality, size, seeders, age, indexer, languages, custom format score, and **Current** / **Downloaded** badges. Approved picks are highlighted, rejected releases fold away with reasons, and grabbing a replacement keeps your existing file until the new download finishes.
- **Downloads:** Shows active downloads (one row per release or season pack) with progress, size, ETA, client, and error details, plus **Recently** imported/grabbed/failed items below. Blocked Sonarr/Radarr downloads offer one-click **Replace existing** / **Import** actions after running safety checks (no need to open the Sonarr/Radarr web UI). Polls every 5 s while open and once a minute otherwise (paused during playback).
- **Add from Search:** Typing 3+ characters in the search bar queries Sonarr and Radarr too, suggesting root folders, quality profiles, tags, and series type based on your existing library (separating anime and non-anime folders automatically). Posters load from TVDB and TMDB.

### Architecture

Single-window design with the video layer underneath GPUI's UI:

- **Windows:** mpv renders into a disabled child window; GPUI's DirectComposition layer composites the UI above it. mpv keeps its own swapchain so hardware decoding and HDR output are preserved.
- **macOS:** mpv renders via its render API into an OpenGL layer below GPUI's Metal view (transparent where no UI draws), keeping VideoToolbox decoding intact.

---

<details>
<summary><strong>Keyboard Shortcuts</strong> (press <code>F1</code> or <code>?</code> in-app; rebindable in Settings → Controls)</summary>

<br />

Every key except `Esc` and `?` can be rebound in **Settings → Controls** (including modifiers like `Ctrl+→`), along with seek step (5–85 s) and volume step. The skip key only activates when a skip button or **Up next** is visible.

| Key | Action |
| --- | --- |
| `Space` / `K` | Play or pause |
| `←` `→` / `J` `L` | Back or forward 10 seconds |
| `Ctrl+←` / `Ctrl+→` | Previous or next intro, recap, credits, or chapter (after skipping an intro, `Ctrl+←` returns to its start) |
| `↑` `↓` | Volume |
| `M` | Mute |
| `S` / `A` | Next subtitle track (including off) / next audio track |
| `C` | Audio and subtitles panel |
| `[` `]` | Slower / faster |
| `Z` / `X` | Subtitles earlier / later by 0.1 s |
| `F`, double-click | Fullscreen |
| Click | Show or hide controls (never pauses) |
| `N` / `E` | Next episode / episode list |
| `Enter` | Skip intro, recap, or preview, or play next episode now |
| `→` / `L` during skip button | Skip intro, recap, or preview |
| `→` / `L` during Up next | Play next episode now |
| `F1`, `?` | Keyboard shortcuts |
| `Esc` | Close panel, leave fullscreen, or return to library |
| `Backspace` | Back to library |

</details>

<details>
<summary><strong>Building from Source &amp; Development Flags</strong></summary>

<br />

Windows requires Visual Studio's C++ build tools; macOS requires Xcode.

```sh
cargo run -- "D:\path\to\movie.mkv"     # or ~/Movies/movie.mkv
```

The first build downloads a pinned libmpv into `third_party/mpv` (verified by SHA-256; see `build/libmpv.rs`). Set `MPV_LIB_DIR` to use your own libmpv or build offline (`libmpv-2.dll` + `mpv.lib` on Windows, `libmpv.dylib` + dylibs on macOS).

Useful commands & environment variables:

- `cargo test`: parser, database, scanner, and playback tests
- `cargo test -- --ignored`: round-trip test against Jellyfin's public demo server
- `cargo run -- <file>`: play a file directly without the library
- `VIDEO_PLAYER_DATA_DIR=<dir>`: use an isolated library directory
- `VIDEO_PLAYER_MPV_LOG=<path>`: write mpv's verbose log
- `VIDEO_PLAYER_MPV_OPTIONS="ao=null ..."`: pass extra space-separated `key=value` mpv options
- `VIDEO_PLAYER_TEST_WINDOW=1`: run cloaked/unfocused for automated UI tests (stays out of system media controls unless `VIDEO_PLAYER_TEST_MEDIA=1`); pair with `VIDEO_PLAYER_TEST_CAPTURE=<dir>` to capture `<name>.ui.png` + `<name>.video.png` when writing `<name>` to `<dir>/request`
- `VIDEO_PLAYER_SKYHOOK=<url>`: override Skyhook metadata URL during test runs
- `VIDEO_PLAYER_MOTION_SCALE=<n>` / `VIDEO_PLAYER_NO_MOTION=1`: slow down or disable animations
- `python scripts/make_icon.py`: regenerate `assets/app.ico` (embedded via `assets/app.rc`)

Release builds have no console window; diagnostics go to `app.log` in the data folder (previous run saved as `app.previous.log`).

</details>

<details>
<summary><strong>Releases</strong></summary>

<br />

Pushing a version tag builds Windows and macOS artifacts on GitHub Actions, runs tests on both platforms, and publishes a release (`.github/workflows/release.yml`):

```sh
git tag v0.2.0 && git push origin v0.2.0
```

Running the workflow manually (**Actions → Release → Run workflow**) builds and tests without publishing. `scripts/bundle-macos.sh` builds the macOS app locally.

</details>

<details>
<summary><strong>Licensing</strong></summary>

<br />

- **Windows libmpv (x64):** self-hosted LGPL-2.1-or-later build from [VladyslavSan/mpv](https://github.com/VladyslavSan/mpv) (branch `videoplayer/0.42`, release `vp-v0.42.0-3`). `LICENSE.LGPL` ships next to `libmpv-2.dll`, and source is attached to that release.
- **macOS libmpv (Apple Silicon, `arm64`):** self-hosted LGPL-2.1-or-later build from [VladyslavSan/mpv](https://github.com/VladyslavSan/mpv) (branch `videoplayer/0.42`, release `vp-v0.42.0-3`), with source attached to that release.

</details>
