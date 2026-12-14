<div align="center">
  <img src="docs/readme/icon.png" alt="youtube-rs app icon" width="96">
  <h1>youtube-rs</h1>
  <p><strong>YouTube, as a native Windows app, written in Rust.</strong></p>
  <p>No Electron, no WebView, no browser engine: one small <code>youtube-rs.exe</code> with your own feed, subscriptions and history, and uBlock Origin, SponsorBlock, Return YouTube Dislike and DeArrow built in.</p>

  <p>
    <a href="https://github.com/Daniel-Geron/youtube-rs/releases/latest"><img src="https://img.shields.io/github/v/release/Daniel-Geron/youtube-rs?style=flat-square&color=e8173a" alt="Latest release"></a>
    <a href="https://github.com/Daniel-Geron/youtube-rs/releases"><img src="https://img.shields.io/github/downloads/Daniel-Geron/youtube-rs/total?style=flat-square&color=e8173a" alt="Downloads"></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-333?style=flat-square" alt="Windows 10 and 11">
    <img src="https://img.shields.io/badge/made%20with-Rust-333?style=flat-square&logo=rust" alt="Made with Rust">
  </p>

  <p>
    <a href="https://github.com/Daniel-Geron/youtube-rs/releases/latest">Download</a> ·
    <a href="#whats-built-in">Features</a> ·
    <a href="#screenshots">Screenshots</a> ·
    <a href="#keyboard">Keyboard</a>
  </p>
</div>

<p align="center">
  <img src="docs/readme/showcase.jpg" alt="youtube-rs playing the Hollow Knight: Silksong trailer in the dark theme, an Ali Abdaal productivity video in the light theme, and Fireship's Rust in 100 Seconds in the pop-out player" width="100%">
</p>

Sign in and it's *your* YouTube: your home feed and recommendations, your subscriptions, your likes, Watch later and history, with the browser extensions you'd normally install built right in.

Videos start in about half a second, and usually instantly: the video that plays next and the thumbnail under your mouse are made ready ahead of time.

No Electron, no WebView, no browser engine: one ~11 MB `youtube-rs.exe` drawn on the CPU (about **15–25 MB of memory**; mpv about 40–60 MB while a video plays, and none when no video is open), and [mpv](https://mpv.io) embedded in the window for playback (GPU-decoded; about 4 % of one core while playing 1080p).

It is built the same way as [gcal-rs](../gcal-rs), [sheets-rs](../sheets-rs) and [whatsapp-rs](../whatsapp-rs): [egui](https://github.com/emilk/egui) drawn by a small CPU rasterizer into a plain Win32 window. It speaks YouTube's own API, the one youtube.com and the YouTube apps use.

> **Unofficial client.** Not affiliated with YouTube or Google. Downloading may be against YouTube's terms; keep it to personal use.

## What's built in

| Extension | What you get here |
|---|---|
| **uBlock Origin** | No ads, ever: videos stream straight from YouTube's video servers without the ad player, and promoted results are dropped from search and feeds. |
| **Return YouTube Dislike** | Dislike counts next to the likes, and the like/dislike ratio bar (hover it for the percentage). |
| **SponsorBlock** | Sponsors are skipped automatically (with an **Unskip** button for 6 s); every category is colored on the seek bar, and per category you choose *Skip automatically / Show in seek bar / Off*. Manual **Skip** button for shown segments, **Jump to highlight**, mute segments, "whole video is sponsored" notice, and a clickable segment list under the description. Uses the privacy-preserving hash-prefix API. |
| **DeArrow** | Community titles and thumbnails replace clickbait ones everywhere (feeds, search, related, player). Hover the title on the watch page to see the original. |
| **Unhook** | Hide the home feed, related videos, comments, Shorts, mixes, live streams, the description; never autoplay; hide watched videos in the feed. |
| **Video Speed Controller** | **S / D** slower / faster (step configurable), **R** reset to 1× (again: back to your speed), **G** preferred speed (1.8×), **Z / X** rewind / advance, **V** show/hide the speed in the corner of the video. Speed is remembered. Shift+wheel over the video changes speed too. |
| **Enhancer for YouTube / Improve YouTube** | Mouse-wheel volume over the video, default quality (144p – 4K / best) and codec (no AV1, or H.264 only), audio-only mode, loop, screenshots (PNG, to *Pictures\YouTube Screenshots*), theater mode, ambient glow (in full screen on a screen of another shape, the black bars fill with the video's blurred colors), mini player while you browse, keep window on top, resume where you left off, watch progress bars on thumbnails, captions toggle, chapters on the seek bar and in the description. |
| **YouTube download button** (the Tampermonkey script) | **Download → MP4 / MP3** under every video and in every video's right-click menu, with progress on the Downloads page (saved to *Downloads* as `Title [id].mp4/.mp3`). |

From the desktop: Windows' media controls (the volume flyout, the lock screen, keyboard media keys and headset buttons) show the video's title, channel and thumbnail, with play/pause, next, previous and seeking. Loud videos are turned down to YouTube's loudness target, as YouTube's own player does (Settings › *Even out loudness*).

And the rest of YouTube: search with suggestions and filters (videos, channels, playlists, newest), paste any YouTube link (video, Shorts, `youtu.be`, `@channel`, playlist) into the search box, channel pages (Videos / Shorts / Live / Playlists), playlists with *Play all*, comments with replies and Top/Newest, clickable timestamps, links and hashtags in descriptions and comments, related videos with infinite scroll, Watch later (middle-click any video), watch history (searchable), a sidebar you can reorder by dragging, and right-to-left text (Hebrew titles, channel names and descriptions read correctly).

### Your account

**Settings → Your YouTube account → Sign in with Firefox** (or Chrome / Edge / Brave): your YouTube cookies are copied from a browser where you're signed in, so there's no password to type. Then, just like youtube.com:

- **Home** is your own recommendations (*For you*) and your *Subscriptions* feed, with the Shorts shelf.
- **Up next** and autoplay are YouTube's pick for you; related videos are personal too.
- **Like / dislike**, **Subscribe** and **Save to Watch later** change your account; **Liked videos** and **Watch later** in the sidebar are your YouTube playlists.
- What you watch goes into your **YouTube history** (turn this off in Settings), so recommendations keep getting better, here and on your phone.
- Your picture is in the top-right corner, with your channel, Liked videos, Watch later and Sign out.

The cookies stay in `%APPDATA%\youtube-rs\cookies.txt` and are only ever sent to youtube.com. Sign out deletes them. (Chromium browsers now encrypt their cookies; Firefox works best.)

### Or without an account

The home page is then a private subscription feed, built from each channel's public RSS feed and stored only on this computer. Subscribe with the button on any channel or video, or import them all:

- **From a browser** where you're signed in to YouTube (Firefox, Chrome, Edge, Brave): yt-dlp reads that browser's YouTube cookies once to list your subscriptions. Close Chromium browsers first; they lock their cookie file while open.
- **From a file**: Google Takeout's `subscriptions.csv`, or a NewPipe / FreeTube export.

## Screenshots

<p align="center">
  <img src="docs/readme/feature-cards.jpg" alt="Ambient mode, the SponsorBlock settings, dislike counts and seek bar segments, the pop-out player, the subscription feed, and the uBlock and DeArrow settings" width="100%">
</p>
<p align="center">
  <img src="docs/readme/themes.jpg" alt="The subscription feed in the light and dark themes" width="100%">
</p>

<sub>Videos shown belong to their creators: Team Cherry, Ali Abdaal, Fireship and Linus Tech Tips, plus a feed of Digital Foundry, Fireship, Linus Tech Tips and Marques Brownlee.</sub>

## Keyboard

| Keys | |
|---|---|
| Space / K | play / pause |
| J / L, ← / → | back / forward 10 s, 5 s |
| ↑ / ↓ | volume |
| M | mute |
| F, double-click | full screen |
| T | theater mode |
| I | mini player |
| C | captions |
| 0 – 9 | jump to 0 – 90 % |
| , / . | previous / next frame |
| Shift+N | next video (never one you just watched) |
| / or Ctrl+L | search |
| Alt+← / Backspace / mouse back button | back |
| Ctrl+, | settings |

## Running

Download `youtube-rs.exe` from the [latest release](../../releases/latest), or build it. It needs four free programs (install once):

```powershell
winget install shinchiro.mpv yt-dlp.yt-dlp Gyan.FFmpeg OpenJS.NodeJS.LTS
```

Node.js runs YouTube's player JavaScript challenges (for the quick signed-in streams, and for yt-dlp, which can also use Deno). If videos stop playing one day, YouTube changed something: `winget upgrade yt-dlp.yt-dlp`.

```powershell
.\build.ps1                          # builds target\release\youtube-rs.exe
.\target\release\youtube-rs.exe
.\target\release\youtube-rs.exe "https://youtu.be/dQw4w9WgXcQ"   # open a video
.\target\release\youtube-rs.exe --search "lofi"                  # open a search
```

`build.ps1` needs Rust and the MSVC C++ build tools (`rust-toolchain.toml` pins the MSVC toolchain).

## How it works

- `yt.rs` talks to YouTube's InnerTube API like youtube.com does (home, search, watch page, comments, channels, playlists, and when signed in your feeds, likes, subscriptions and Watch later). Responses are walked for the renderers it knows instead of fixed paths, so small layout changes on YouTube's side don't break it. `auth.rs` signs requests the way youtube.com does (`SAPISIDHASH`).
- `streams.rs` finds the video streams, asking several ways at once and taking the first that works: the API of YouTube's iOS apps (~0.3 s, direct stream links), and when you're signed in YouTube's web API as Safari asks it (~0.3 s; its HLS playlists play once `jsc.rs` solves the playlist's JavaScript challenge with [yt-dlp's solver](src/ejs), ~0.1 s). Otherwise yt-dlp (~4 s, longer when YouTube would have shown an ad first). Results are cached for hours and fetched ahead of time for the next video and hovered thumbnails, so most videos start at once.
- `player.rs` starts mpv in the background when the app opens, with `--wid` pointing at a child window of ours. That window is disabled, so mouse and keyboard stay with the app (one set of shortcuts, wheel volume). mpv is controlled over its JSON IPC pipe; SponsorBlock skipping runs on the IPC event thread, the moment playback reaches a segment. Our menus, tooltips and full-screen controls that overlap the video are cut out of the video window with a window region, so they stay visible. mpv is in a job object and can't outlive the app.
- `ext.rs`: Return YouTube Dislike, SponsorBlock and DeArrow APIs. `feed.rs`: RSS subscription feed. `images.rs`: a LIFO thumbnail loader with a disk cache that frees textures you've scrolled past.

## Your data

Settings, subscriptions, history, resume positions, Watch later and (if you signed in) your YouTube cookies: `%APPDATA%\youtube-rs`. Thumbnail cache: `%LOCALAPPDATA%\youtube-rs\cache` (pruned after two weeks).
