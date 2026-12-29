<p align="center">
  <img src="src-tauri/icons/128x128.png" width="72" alt="DownLite icon" />
</p>

<h1 align="center">DownLite</h1>

<p align="center">
  A small, fast download manager for Windows, written in Rust with Tauri.<br />
  It splits each file across parallel connections, resumes where it stopped, downloads torrents and magnet links, and takes over downloads from your browser.
</p>

<p align="center">
  <a href="https://github.com/PourquoiPasMoi/downlite/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/PourquoiPasMoi/downlite?color=e5a13a&label=release" /></a>
  <img alt="Windows 10 and 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-2b2b2e" />
  <img alt="Size" src="https://img.shields.io/badge/exe-about%209%20MB-2b2b2e" />
</p>

![DownLite main window in dark mode, with two downloads running and the flow chart open](docs/screenshots/main-dark.png)

The app is a single 9 MB executable that uses about 30 MB of memory. It draws its window with the WebView2 runtime that ships with Windows, so there is no bundled browser.

## Features

### Downloading

- Each file is split into up to 32 parts (8 by default) that download at the same time over separate connections.
- When a connection finishes its part, it takes half of the largest part still left, so every connection stays busy until the file is done. A slow connection never holds up the end of a download.
- Downloads can be stopped and resumed, also after closing the app or restarting the computer, as long as the server supports byte ranges. Servers that do not get a single connection that starts over after an error.
- Connections that fail are retried with growing pauses. If a server refuses extra connections, the remaining ones take over its work.
- Partial files are written as sparse files, so starting a 5 GB download does not first fill the disk with zeros.
- A global speed limit and a limit on how many downloads run at once. A single download can also get a lower limit of its own (select it, then set one in the panel or in the right-click menu); the tighter of the two applies. Settings → Downloads can change the global limit by time of day and weekday, for example unlimited at night and 500 KB/s the rest of the time.
- When the connection drops or the server is busy, a download waits and tries again every few minutes (growing up to five), then carries on from where it stopped. A missing or refused file (404, 403) or a full disk is reported at once instead. Settings → Downloads can also resume the downloads that were running when the app closed.
- Checksums: the details panel of a finished download calculates SHA-256, SHA-1 and MD5 in the background (with progress and Cancel) and compares them with a value you paste. Add download takes an optional expected checksum that is checked when the download finishes, with a notification if it does not match.
- Proxy: Settings → Network uses no proxy, the one Windows is set to use, or a manual HTTP, HTTPS or SOCKS5 proxy with an optional user name and password. It applies to downloads, address checks and update checks. Torrents do not use it.
- Logins: when a site asks for a user name and password (HTTP Basic), DownLite asks for them and can remember them for that site. Remembered logins and the proxy password are encrypted with Windows DPAPI in their own file, and are never part of the settings file or an export.

### Videos and streams

- A DownLite button appears on a video when the mouse is over it, in the corner of the player. Press it and the qualities of the video are listed right there, with their sizes. Pick one and the download starts in DownLite, in the background: no window opens.
- YouTube: DownLite reads the video by itself, with no other program to install (no yt-dlp, no ffmpeg). It offers every quality as one MP4, up to 4K (H.264 up to 1080p, AV1 above), or the sound alone as an M4A. The picture and the sound are separate files on YouTube: DownLite downloads both in parts over several connections and joins them into one ordinary MP4 itself, without re-encoding. Stop and Resume keep every finished part. Paste a YouTube address in Add download and it lists the same qualities.
- Other pages: give DownLite the address of a page and it looks in it for a stream, a video file or an embedded YouTube player, and offers that instead of the page.
- The browser extension also notices video and audio on the page you are watching: plain files, HLS playlists (.m3u8) and DASH manifests (.mpd). The icon shows how many, and its window lists them with a "Download with DownLite" button each. Live streams and protected (DRM) ones are listed but cannot be sent, and it says why.
- DownLite saves HLS and DASH streams by itself, with no other program. Add download lists the qualities of a stream (resolution and bit rate, with a rough size) and you pick one. The parts are fetched over several connections with the same speed limits, proxy and retries as any download, kept in a `<name>.parts` folder, and joined into one file (`.ts`, `.mp4`, `.webm`). Stop and Resume keep every finished part.
- HLS: master and media playlists, AES-128 encryption (key address and IV), byte-range parts and fMP4 initialisation sections. DASH: one period with a segment template (timeline or fixed length), a segment list, or a single file.
- When a stream keeps its sound apart from the picture, the sound is saved as a second file next to the video (`name (audio).m4a`), and the window says so. They are not joined, because that needs ffmpeg.
- Not supported, and said so in the window: live streams (no end yet), protected streams (SAMPLE-AES, Widevine, FairPlay, PlayReady: DownLite does not try to get around any protection), and DASH with more than one period.
- YouTube limits: videos that need a sign-in (age-restricted, private, members only) and live streams are not saved. YouTube changes its player service from time to time; what DownLite depends on is in one table at the top of `src-tauri/src/engine/tube.rs`.

### Torrents

- Paste a magnet link in Add download, drop `.torrent` files on the window, pick one with the "Torrent file" button, or right-click a magnet link in the browser.
- Torrents show up in the same list, under their own Torrents category, with download and upload speed. The file map shows each file of the torrent, the flow chart shows download above and upload below, and the details panel lists the connected peers with their speeds. "Find more peers" asks the trackers, DHT and local network again.
- Torrents are saved in `Downloads\Torrents`. A torrent with several files gets its own folder.
- A finished torrent stops by default. Press "Start seeding" to share it, or choose "Keep seeding" in Settings.
- Magnet links and `.torrent` files open in DownLite (Settings → Torrents). If you picked another app for them in Windows before, the same page opens Windows' Default apps so you can switch.
- Torrents survive restarts and continue where they stopped. The global speed limit applies to them too.
- The torrent engine is [librqbit](https://github.com/ikatson/rqbit) (Apache-2.0). It only starts once you add a torrent.

### Organizing

- Files are sorted into Compressed, Documents, Music, Programs and Video folders by extension, or saved to one folder if you turn that off. Settings → Categories lets you add, rename and delete categories and choose their file types and folders.
- Search the list as you type (Ctrl+F, Esc clears) and click a column header to sort by name, size, progress, speed or date. The sort is remembered.
- Settings → General has a theme (System, Dark, Light) and a few accent colours. Settings → Export and import saves your settings and download list to one file and merges them back.
- A left click on the tray icon opens a small panel with the total speed, the running downloads, Resume all, Stop all and Open app. A right click keeps the menu.
- A file name that already exists gets a number, like `report (1).pdf`.
- When a link expires, "Change address" points the download at a fresh link and keeps the progress, provided it is the same file.
- Right-click a download to open it, show it in its folder, copy its address, download it again or delete it.

### Watching a download

![Light mode with the flow chart for a video download](docs/screenshots/main-light.png)

The panel at the bottom shows the selected download. The flow chart plots the last minute of speed: the amber line is the total and each colored band below it is one connection, mirrored in grey underneath. The file map shows where in the file each connection is writing. Drag the top edge of the panel to make it taller or shorter.

### Adding downloads

![Add download dialog with a checked address](docs/screenshots/add-download.png)

- Paste an address anywhere in the window, press Ctrl+N, or paste several addresses at once, one per line. "Import from file" adds the links of a .txt file, and you can drop a link or selected text from a browser, or a .txt list, on the window.
- "Check address" reads the file name, size and type from the server before you start.
- "Grab links" is for file hosts, where every address opens a page with one big download button. Paste the addresses of those pages (or the address of a page that lists them) and DownLite opens each one, finds the file behind the button and lists it with its name and size. Tick the files you want, choose one folder for all of them if you like, then start them or keep them for later. If such an address has expired by the time its turn comes, DownLite reads it again from the page. Pages that ask for a captcha, a countdown or a login cannot be read this way.
- Copying a link to a file anywhere in Windows (a `.zip`, `.exe`, `.iso`, `.mp4` and so on) or a magnet link brings up the dialog with the address filled in. Copying several addresses at once opens the link grabber with them. Turn this off in Settings.
- The browser extension hands downloads from Chrome, Edge or Brave to the app, together with the cookies and referrer, so downloads behind a login still work.

### Scheduling and background

![Scheduler dialog](docs/screenshots/scheduler.png)

- Start unfinished downloads at a set time on chosen days, stop them at another time, and then do nothing, exit, sleep or shut down the computer (with a warning you can cancel, in the window or with `shutdown /a`).
- "When done" in the toolbar does the same once, for whatever is in the list right now, downloads and torrents alike (a torrent that is seeding counts as finished). It resets after it has run, and when the app restarts.
- Closing the window keeps the app in the tray. The tray icon shows the current speed and has Resume all, Stop all and Exit.
- Optional start with Windows, straight into the tray.
- Windows notifications when a download finishes or fails.

![Settings dialog](docs/screenshots/settings.png)

### Updates

The app checks the latest release on this repository a few seconds after it starts and every six hours. When a newer version is out, an "Update to x.y.z" button appears in the title bar. Clicking it shows the release notes; "Update and restart" downloads the new exe, swaps it in and starts it. You can also check by hand in Settings.

## Install

1. Download `DownLite.exe` from the [latest release](https://github.com/PourquoiPasMoi/downlite/releases/latest).
2. Put it in a folder you keep, for example `C:\Apps\DownLite\`, and run it.

Upgrading from IDM Light 1.0.x: the app updates itself, and the first start as DownLite copies your settings and download list over.

There is no installer. Settings and the download list are stored in `%APPDATA%\com.downlite.app`. Windows SmartScreen may warn the first time because the exe is not code signed; choose "More info" and "Run anyway".

### Browser extension

The extension is built into the app. Open Settings, then Browser extension, and follow the five steps:

1. "Save extension files" writes it to `Documents\DownLite Extension`.
2. Open the browser's extensions page (the buttons open Chrome, Edge or Brave for you).
3. Turn on Developer mode.
4. Click "Load unpacked" and choose the `DownLite Extension` folder.
5. Pin it. Its popup says "Connected to DownLite", and the Settings page shows it as connected.

The extension needs the `webRequest` permission (on top of downloads, contextMenus, cookies, storage and scripting) to see which videos a page loads. It only watches: it never blocks or changes a request, and it keeps what it finds in memory, per tab, until the tab closes. "Look for videos and streams on pages" in its window turns this off.

The extension talks to the app on `127.0.0.1:47321`. That endpoint only accepts requests that come from an extension and carry its header, so web pages cannot add downloads. When the app is not running, the browser downloads the file itself.

## Keyboard

| Key | Action |
| --- | --- |
| Ctrl+N | Add download |
| Ctrl+V | Paste an address anywhere to add it |
| Space | Stop the selected download |
| Enter | Resume, or open a finished file |
| Del | Delete the selected download |

## Build from source

You need Rust (stable), Node.js 20 or newer, and the Visual Studio C++ build tools.

```bash
git clone https://github.com/PourquoiPasMoi/downlite.git
cd downlite
npm install
npm run dev          # run with live reload
npm run tauri build -- --no-bundle   # release exe in src-tauri/target/release
```

Run the engine tests with:

```bash
cd src-tauri
cargo test
```

The tests start a local HTTP server and check segmented downloads byte for byte, stop and resume, splitting of a slow part, and servers without range support. `tests/streams.rs` makes small HLS and DASH streams (plain, AES-128, byte ranges, fMP4, a separate audio rendition) and checks the joined files, stop and resume per part, the speed limit and proxy, and the refusals. The same file has a stand-in for YouTube (its player service and two small fragmented MP4 tracks) and checks the listed qualities, the download in parts, the joined MP4 byte for byte, stop and resume, and the fallback when files are refused; the real site is never contacted. `cargo test --test real real_youtube -- --ignored --nocapture` downloads one real video in its smallest quality. The extension's detection has Node tests:

```bash
node --test tests/extension.test.js
```

## Project layout

```
src-tauri/src/engine/   download engine: segments, retries, queue, persistence
src-tauri/src/          app shell: tray, browser bridge, clipboard, updater
ui/                     the window (plain HTML, CSS and JavaScript)
extension/              Chrome / Edge extension
```

The window talks to the engine only through the commands in `src-tauri/src/commands.rs` and two events, `downloads:update` and `external:add`. The UI can be replaced without touching the engine.

## Releasing a new version

1. Change the version in `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json` and `package.json`.
2. Build with `npm run tauri build -- --no-bundle`.
3. Create a GitHub release with the tag `vX.Y.Z` and attach the exe as `DownLite.exe`.

Installed copies find the release on their next check.
