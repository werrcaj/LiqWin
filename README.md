<p align="center"><img src="assets/app.png" width="120" alt="LiqWin icon"></p>
<h1 align="center">LiqWin</h1>
<p align="center">A floating liquid-glass dock that takes the place of the Windows taskbar.</p>
<p align="center">
  <img src="https://img.shields.io/badge/status-beta-F59E0B" alt="Status: beta">
  <img src="https://img.shields.io/badge/Windows-11-0078D4" alt="Windows 11">
  <img src="https://img.shields.io/badge/Rust-wgpu-B7410E" alt="Rust, wgpu">
  <img src="https://img.shields.io/badge/languages-9-7A46E8" alt="9 languages">
  <img src="https://img.shields.io/badge/license-MIT-2EA44F" alt="MIT license">
</p>
<p align="center"><a href="https://github.com/werrcaj/LiqWin/releases/latest/download/LiqWin-Setup.exe"><img src="docs/download.png" width="290" alt="Download for Windows 11"></a></p>
<p align="center"><a href="#what-it-does">Features</a> · <a href="#install">Install</a> · <a href="#resource-use">Resource use</a> · <a href="#privacy">Privacy</a> · <a href="#build">Build</a> · <a href="../../releases">All versions</a> · <a href="README.tr.md"><b>Türkçe</b></a></p>

<p align="center"><img src="docs/hero.png" width="880" alt="The dock at the top of a desktop, with the music card showing lyrics and the notification card open under it"></p>

> [!NOTE]
> **LiqWin is in beta.** It runs every day on the PC it is developed on, but has hardly been tried on others. Expect rough edges, and please report what breaks under [Issues](../../issues).

## What it does

<table>
<tr><td nowrap>🫧 <b>Liquid glass</b></td><td>Bends and blurs the desktop behind it, live. Transparency, blur, refraction, tint and shape can all be set.</td></tr>
<tr><td nowrap>🚀 <b>Apps</b></td><td>Pinned and open apps, window previews (minimized windows too), jump lists, drag to pin and reorder, per-app volume with the wheel.</td></tr>
<tr><td nowrap>🔎 <b>Own Start menu</b></td><td>Search for apps, settings and files. A right click on the button opens system tools. The button takes your colour or photo.</td></tr>
<tr><td nowrap>⌨️ <b>Windows key</b></td><td>Choose what it does alone: Start, Windows' own Start, show the desktop, Task View, open an app, or nothing.</td></tr>
<tr><td nowrap>🧩 <b>Tiles</b></td><td>CPU, memory, GPU, battery, volume, network, notifications, clock, calendar, timer, weather, clipboard history, recent files, screen time, USB eject and more.</td></tr>
<tr><td nowrap>🎵 <b>Music</b></td><td>Cover, controls and lyrics that follow the song.</td></tr>
<tr><td nowrap>🐱 <b>A picture in the dock</b></td><td>A GIF, a video or a photo, with a small editor.</td></tr>
<tr><td nowrap>🌍 <b>9 languages</b></td><td>English, Türkçe, Deutsch, Español, Français, Português (Brasil), Русский, 简体中文, 日本語.</td></tr>
</table>

### Start menu

<p align="center"><img src="docs/startmenu.png" width="640" alt="The Start menu under the dock: search box, pinned apps, recommended files, all apps, user and power button"><br><sub>Pinned apps, recent files and all apps. Type to search; drag to put the icons in order.</sub></p>

### Cards

<p align="center"><img src="docs/cards.webp" width="880" alt="Clicking the tiles opens their cards one after another: music, system, sound, background apps, network, notifications, calendar"><br><sub>Music, system, sound, background apps, network, notifications and calendar, each opened with a click.</sub></p>

<p align="center"><img src="docs/cards.png" width="840" alt="Notifications, music with lyrics, system load, weather, calendar with timer, and power cards"></p>

### In motion

<p align="center"><img src="docs/dock.gif" width="880" alt="The dock with the pointer passing over it: a cat video, Start, apps, music, CPU, memory, GPU, volume, tray, network, notifications and clock"></p>

<p align="center"><img src="docs/start.webp" width="640" alt="The Start button bursts, spins in another colour and hops as a photo"><br><sub>The Start button: its own picture, any colour or a photo, with a click animation to choose.</sub></p>

| Minimize and restore | Drag a window |
| --- | --- |
| <img src="docs/minimize.webp" width="400" alt="A window pours into its dock icon and comes back"> | <img src="docs/drag.webp" width="400" alt="A dragged window ripples like cloth"> |

| Music and lyrics | Notifications |
| --- | --- |
| <img src="docs/music.webp" width="440" alt="Lyrics fill up while the song plays"> | <img src="docs/notifications.webp" width="300" alt="Notifications come in and are cleared"> |

### Settings

| Glass | Looks |
| --- | --- |
| <img src="docs/glass.png" alt="Glass settings"> | <img src="docs/appearance.png" alt="Appearance settings"> |
| **Windows key and clicks** | **Picture editor** |
| <img src="docs/behaviour.png" alt="Behaviour settings"> | <img src="docs/editor.png" alt="Editor for the dock picture"> |

<sub>The dock, the Start menu and the opening cards are captures of the running dock, with made-up contents; the first picture is two captures put together, as one card is open at a time. The other pictures are drawn by the app itself, with sample data; the minimize animation is shown at half speed.</sub>

## Install

<img src="docs/setup.webp" width="300" align="right" alt="The setup window">

1. Download [`LiqWin-Setup.exe`](https://github.com/werrcaj/LiqWin/releases/latest/download/LiqWin-Setup.exe) and run it.
2. Pick the language and press **Install**.
3. Windows asks for administrator rights. The dock runs elevated so that it can also handle windows of elevated apps; what you open from it runs with normal rights. Your own account must be an administrator: LiqWin installs for the account that says yes.

The file is not signed, so Windows SmartScreen may warn about it.

The dock opens with ready-made settings, hides the Windows taskbar and starts when you sign in. All of it can be changed in **LiqWin Settings** (a shortcut is on the desktop). The taskbar comes back when the dock closes.

To update, run the newer `LiqWin-Setup.exe`; your settings are kept. To remove it, use Settings > Apps > Installed apps.

<br clear="both">

## Requirements

- Windows 11, 64-bit. This is where it is developed and tested.
- Windows 10 version 2004 or later may work, but it has not been tested. Expect differences: Windows 10 has no system-drawn rounded corners or acrylic for such windows, and the list of background apps relies partly on Windows 11.
- Windows 7 and 8 are not supported: the dock needs DirectX 12 and Windows 10 features.
- Some anti-cheats block key presses made by programs while their game runs (seen with Counter-Strike 2 and FACEIT). Switching virtual desktops from the dock then does nothing until the game is closed, and less common Windows key shortcuts need the key held for half a second first.

## Resource use

| | CPU | GPU | Memory | Video memory |
| --- | --- | --- | --- | --- |
| **At rest**, video in the dock playing | 0.1 % | 0.3 % | 137 MB | 127 MB |
| **Busiest**, redrawing 240 times a second | 1 % | 2.3 % | 136 MB | – |

Share of the whole processor and graphics card, measured on Windows 11 with an 8-core desktop processor, a mid-range graphics card and a 2560 × 1440, 240 Hz screen. A slower PC shows higher numbers. While a fullscreen game is in front, the dock pauses its glass, meters and music effects. It takes about 60 MB on disk.

## Privacy

There is no account, telemetry or automatic update. Settings and usage counts stay in `%APPDATA%\LiqWin`. The dock goes online only for:

| Feature | Sent | To |
| --- | --- | --- |
| Lyrics (while the player is open; can be switched off) | song title and artist | lrclib.net, music.163.com |
| Weather (only with a city typed in) | that city's name, then its coordinates | open-meteo.com |

A web search or an address typed in the search box opens in your browser, the search with Bing.

## Build

Needs [Rust](https://rustup.rs) (MSVC toolchain) and the Windows SDK.

```powershell
.\build.ps1    # dist\LiqWin-Setup.exe
cargo test
```

`installer/defaults` holds the first settings and pictures.

### Translations

`lang/<code>.txt` has one `English<TAB>translation` per line. Missing lines show in English. For a new language add its file and its line in `src/i18n.rs`.

## Credits

- Portions adapted from [WinGlass](https://github.com/Ayoub-Yone/WinGlass) (MIT, `LICENSE-WinGlass`).
- Glass shading based on liquid-glass-studio by Charles Yin (MIT, `LICENSE-liquid-glass-studio`).
- `vendor/egui-wgpu` is a changed copy of [egui](https://github.com/emilk/egui)'s egui-wgpu (MIT or Apache-2.0).

LiqWin is not affiliated with Microsoft or with the makers of the apps whose icons appear in the pictures. Names and icons belong to their owners.

LiqWin itself is under the [MIT license](LICENSE).
