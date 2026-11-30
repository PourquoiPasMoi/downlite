<p align="center">
  <img src="src-tauri/icons/128x128.png" width="72" alt="IDM Light icon" />
</p>

<h1 align="center">IDM Light</h1>

<p align="center">
  A small, fast download manager for Windows, written in Rust with Tauri.<br />
  It splits each file across parallel connections, resumes where it stopped, and takes over downloads from your browser.
</p>

<p align="center">
  <a href="https://github.com/PourquoiPasMoi/idm-light/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/PourquoiPasMoi/idm-light?color=e5a13a&label=release" /></a>
  <img alt="Windows 10 and 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-2b2b2e" />
  <img alt="Size" src="https://img.shields.io/badge/exe-about%204%20MB-2b2b2e" />
</p>

![IDM Light main window in dark mode, with two downloads running and the flow chart open](docs/screenshots/main-dark.png)

The app is a single 4 MB executable that uses about 30 MB of memory. It draws its window with the WebView2 runtime that ships with Windows, so there is no bundled browser.

## Features

### Downloading

- Each file is split into up to 32 parts (8 by default) that download at the same time over separate connections.
- When a connection finishes its part, it takes half of the largest part still left, so every connection stays busy until the file is done. A slow connection never holds up the end of a download.
- Downloads can be stopped and resumed, also after closing the app or restarting the computer, as long as the server supports byte ranges. Servers that do not get a single connection that starts over after an error.
- Connections that fail are retried with growing pauses. If a server refuses extra connections, the remaining ones take over its work.
- Partial files are written as sparse files, so starting a 5 GB download does not first fill the disk with zeros.
- A global speed limit and a limit on how many downloads run at once.

### Organizing

- Files are sorted into Compressed, Documents, Music, Programs and Video folders by extension, or saved to one folder if you turn that off.
- A file name that already exists gets a number, like `report (1).pdf`.
- When a link expires, "Change address" points the download at a fresh link and keeps the progress, provided it is the same file.
- Right-click a download to open it, show it in its folder, copy its address, download it again or delete it.

### Watching a download

![Light mode with the flow chart for a video download](docs/screenshots/main-light.png)

The panel at the bottom shows the selected download. The flow chart plots the last minute of speed: the amber line is the total and each colored band below it is one connection, mirrored in grey underneath. The file map shows where in the file each connection is writing. Drag the top edge of the panel to make it taller or shorter.

### Adding downloads

![Add download dialog with a checked address](docs/screenshots/add-download.png)

- Paste an address anywhere in the window, press Ctrl+N, or paste several addresses at once, one per line.
- "Check address" reads the file name, size and type from the server before you start.
- Copying a link to a file anywhere in Windows (a `.zip`, `.exe`, `.iso`, `.mp4` and so on) brings up the dialog with the address filled in. Turn this off in Settings.
- The browser extension hands downloads from Chrome, Edge or Brave to the app, together with the cookies and referrer, so downloads behind a login still work.

### Scheduling and background

![Scheduler dialog](docs/screenshots/scheduler.png)

- Start unfinished downloads at a set time on chosen days, stop them at another time, and then do nothing, exit, sleep or shut down the computer (with a 60 second warning that `shutdown /a` cancels).
- Closing the window keeps the app in the tray. The tray icon shows the current speed and has Resume all, Stop all and Exit.
- Optional start with Windows, straight into the tray.
- Windows notifications when a download finishes or fails.

![Settings dialog](docs/screenshots/settings.png)

### Updates

The app checks the latest release on this repository a few seconds after it starts and every six hours. When a newer version is out, an "Update to x.y.z" button appears in the title bar. Clicking it shows the release notes; "Update and restart" downloads the new exe, swaps it in and starts it. You can also check by hand in Settings.

## Install

1. Download `IDM-Light.exe` from the [latest release](https://github.com/PourquoiPasMoi/idm-light/releases/latest).
2. Put it in a folder you keep, for example `C:\Apps\IDM Light\`, and run it.

There is no installer. Settings and the download list are stored in `%APPDATA%\com.idmlight.app`. Windows SmartScreen may warn the first time because the exe is not code signed; choose "More info" and "Run anyway".

### Browser extension

1. Open `chrome://extensions` (or `edge://extensions`).
2. Turn on Developer mode.
3. Click "Load unpacked" and choose the `extension` folder from this repository.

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
git clone https://github.com/PourquoiPasMoi/idm-light.git
cd idm-light
npm install
npm run dev          # run with live reload
npm run tauri build -- --no-bundle   # release exe in src-tauri/target/release
```

Run the engine tests with:

```bash
cd src-tauri
cargo test
```

The tests start a local HTTP server and check segmented downloads byte for byte, stop and resume, splitting of a slow part, and servers without range support.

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
3. Create a GitHub release with the tag `vX.Y.Z` and attach the exe as `IDM-Light.exe`.

Installed copies find the release on their next check.

## Disclaimer

IDM Light is an independent project. It is not affiliated with, endorsed by or connected to Tonec Inc. or Internet Download Manager.
