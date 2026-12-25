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
    <a href="#features">Features</a> ·
    <a href="#keyboard">Keyboard</a>
  </p>
</div>

<p align="center">
  <img src="docs/readme/showcase.jpg" alt="youtube-rs playing the Hollow Knight: Silksong trailer in the dark theme, an Ali Abdaal productivity video in the light theme, and Fireship's Rust in 100 Seconds in the pop-out player" width="100%">
</p>
<p align="center">
  <img src="docs/readme/feature-cards.jpg" alt="Ambient mode, the SponsorBlock settings, dislike counts and seek bar segments, the pop-out player, the subscription feed, and the uBlock and DeArrow settings" width="100%">
</p>
<p align="center">
  <img src="docs/readme/memory.jpg" alt="Memory use on the same channel page: youtube-rs 23 MB, Microsoft Edge with one tab 211 MB. Playing a video, youtube-rs and its video player use 102 MB together." width="100%">
</p>
<p align="center">
  <img src="docs/readme/themes.jpg" alt="The subscription feed in the light and dark themes" width="100%">
</p>

<sub>Videos shown belong to their creators: Team Cherry, Ali Abdaal, Fireship and Linus Tech Tips, plus a feed of Digital Foundry, Fireship, Linus Tech Tips and Marques Brownlee.</sub>

Sign in and it's *your* YouTube: your recommendations, subscriptions, likes, Watch later and history.

- **Fast:** videos start in about half a second, and usually instantly, because the next video and the one under your mouse are loaded ahead of time.
- **Light:** one ~12 MB exe using about **20–55 MB of memory**, plus 40–80 MB for [mpv](https://mpv.io) while a video is open. Playing 1080p takes about 4 % of one CPU core.

> **Unofficial client.** Not affiliated with YouTube or Google. Downloading may be against YouTube's terms; keep it to personal use.

## Install

1. Install the free programs it uses (once):

   ```powershell
   winget install shinchiro.mpv yt-dlp.yt-dlp Gyan.FFmpeg OpenJS.NodeJS.LTS
   ```

2. Download `youtube-rs.exe` from the [latest release](https://github.com/Daniel-Geron/youtube-rs/releases/latest) and run it.

If videos stop playing one day, YouTube probably changed something: run `winget upgrade yt-dlp.yt-dlp`.

## Features

### Extensions, built in

| Extension | What you get |
|---|---|
| **uBlock Origin** | No ads in videos, and no promoted results in search and feeds. |
| **Return YouTube Dislike** | Dislike counts and the like/dislike ratio bar. |
| **SponsorBlock** | Skips sponsors automatically, with an **Unskip** button. Each category can be skipped, shown in the seek bar or turned off. Also has **Jump to highlight**, mute segments and a segment list under the description. |
| **DeArrow** | Community titles and thumbnails instead of clickbait, a frame from the video where nobody submitted a thumbnail, and titles in title case or sentence case instead of all caps. Hover the title on the watch page to see the original. |
| **Unhook** | Hide the home feed, related videos, comments, Shorts, mixes, live streams, descriptions or watched videos. |
| **Video Speed Controller** | Speed shortcuts (see [Keyboard](#keyboard)), Shift+wheel over the video, and a remembered speed. |
| **Enhancer for YouTube / Improve YouTube** | Default quality (144p to 4K) and codec, audio-only mode, loop, screenshots, theater mode, mouse-wheel volume and keep on top. |
| **YouTube download button** | Download any video as MP4 or MP3, from under the video or its right-click menu. |

### Player

- Plays the videos you downloaded, offline too, or any video file you drop on the window
- Pop-out player, and a mini player while you browse
- A queue: **Play next** and **Add to queue** on any video's menu
- Up next countdown when a video ends, with Cancel and Play now
- The video shrinks into the corner while you read the comments
- Ambient mode: the video's colors glow around the player, and fill the black bars in full screen
- Chapters on the seek bar, and resume where you left off (Home offers the video you left partway)
- Most replayed: hover the seek bar to see which parts people watch again
- Captions in every language the video has, and a transcript you can search and click to jump to
- Sleep timer, speed, quality, captions and ambient mode in the player's settings menu
- Shuffle and loop a playlist, or start one on a random video
- Shorts play in a tall player of their own: the wheel or ↑ / ↓ goes to the next one, with the comments beside it
- Thumbnails play a preview when you hover them
- Click the clock to see the time left
- Loud videos turned down to YouTube's loudness target
- Windows media controls and keyboard media keys

### Browsing

- Search with suggestions, chips and YouTube's filters (upload date, type, length, features, sort), or paste any YouTube link (Ctrl+V works anywhere)
- Channels with their banner, links and About, their Shorts, Playlists and Posts, and search inside a channel
- Playlists, comments with replies, and endless related videos with YouTube's chips
- Searchable history, and Watch later (the clock on a thumbnail, or middle-click)
- Undo after unsubscribing or removing a video from Watch later or history
- Downloads with speed and time left, Cancel and Try again
- A sidebar you can reorder by dragging, and the window opens where you left it
- Right-to-left text, such as Hebrew titles

## Your account

Go to **Settings → Your YouTube account → Sign in with Firefox** (or Chrome / Edge / Brave). With Firefox, this copies the YouTube cookies you already have there. Chrome, Edge and Brave don't let other apps read their cookies, so they open a window where you sign in once.

- Home, Up next and related videos are personal to you, with YouTube's topic chips on Home.
- Likes, subscriptions, Watch later and **Save** (to any of your playlists, or a new one) change your real account.
- The bell shows your notifications.
- What you watch goes into your YouTube history (you can turn this off in Settings).
- More than one channel on your account (a brand channel)? Pick the one to use from your picture's menu, or in Settings.

The cookies stay in `%APPDATA%\youtube-rs\cookies.txt` and are only ever sent to youtube.com. Signing out deletes them.

### Without an account

Home is then a private subscription feed, stored only on this computer. Subscribe from any channel or video, or import your subscriptions:

- **From a browser** where you're signed in to YouTube. Chrome, Edge and Brave open a window to sign in.
- **From a file:** Google Takeout's `subscriptions.csv`, or a NewPipe / FreeTube export.

## Keyboard

| Keys | Action |
|---|---|
| Space / K | play / pause |
| ← / → | back / forward 5 s |
| J / L | back / forward 10 s |
| Z / X | back / forward by a step you choose |
| 0 – 9 | jump to 0 – 90 % |
| , / . | previous / next frame |
| S / D | slower / faster |
| R | reset speed to 1× (again: back to your speed) |
| G | preferred speed (1.8×) |
| V | show / hide the speed |
| ↑ / ↓ | volume (on a Short: previous / next Short) |
| M | mute |
| C | captions |
| F, double-click | full screen |
| T | theater mode |
| I | mini player |
| P | pop-out player |
| Shift+N / Shift+P | next / previous video |
| / or Ctrl+L | search |
| Alt+←, Backspace, mouse back button | back |
| Middle-click, or hold and drag | scroll with the mouse (on a video card only hold and drag; a click saves to Watch later) |
| Page Up / Page Down, Home / End | scroll the page |
| Ctrl+Plus / Ctrl+Minus, Ctrl+wheel | zoom in / out (Ctrl+0: back to 100 %) |
| Ctrl+, | settings |
| ? or F1 | all shortcuts |

## Build

Needs Rust and the MSVC C++ build tools.

```powershell
.\build.ps1                                                      # builds target\release\youtube-rs.exe
.\target\release\youtube-rs.exe "https://youtu.be/dQw4w9WgXcQ"   # open a video
.\target\release\youtube-rs.exe --search "lofi"                  # open a search
```

## How it works

The interface is [egui](https://github.com/emilk/egui), drawn on the CPU into a plain Win32 window, as in [calendar-rs](https://github.com/Daniel-Geron/calendar-rs), [sheets-rs](https://github.com/Daniel-Geron/sheets-rs) and [Whatsapp-rs](https://github.com/Daniel-Geron/Whatsapp-rs).

- **`yt.rs`** talks to InnerTube, the API youtube.com itself uses. It searches responses for the parts it knows instead of relying on fixed paths, so small changes on YouTube's side don't break it. **`auth.rs`** signs the requests.
- **`streams.rs`** finds the video streams. It asks YouTube's iOS API and, when you're signed in, its web API at the same time (~0.3 s each), and falls back to yt-dlp (~4 s). YouTube's JavaScript challenges run in Node.js; for the web API, **`jsc.rs`** solves them with [yt-dlp's solver](src/ejs).
- **`player.rs`** embeds mpv in a child window and controls it over its JSON IPC pipe. Menus that overlap the video are cut out of that window; the full-screen controls are drawn by mpv.
- **`ext.rs`** covers Return YouTube Dislike, SponsorBlock and DeArrow, **`feed.rs`** the RSS subscription feed, and **`images.rs`** thumbnails.

## Your data

- `%APPDATA%\youtube-rs`: settings, subscriptions, history, Watch later and, if you signed in, your YouTube cookies
- `%LOCALAPPDATA%\youtube-rs\cache`: thumbnails, deleted after two weeks
- `%LOCALAPPDATA%\youtube-rs\crash.log`: what happened, if the app ever crashes or stops responding
