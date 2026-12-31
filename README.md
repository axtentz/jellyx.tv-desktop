# JellyX.TV Desktop (`jellyx.tv-desktop`)

Native cross-platform Desktop client for **Linux** and **Windows** powered by **Rust**, **Tauri v2**, and embedded **libmpv**, sharing its visual shell with [`axtentz/jellyx.tv-smartv`](https://github.com/axtentz/jellyx.tv-smartv).

## Features
- Native `libmpv` video playback (`vo=gpu`, hardware decoding `vaapi` / `auto-safe`, embedded ASS/SSA/PGS & external subtitles).
- 1:1 Kotlin TV iconography, Material3 TV buttons, borderless seekbar, 5s OSD auto-hide, and centered drawers/modals.
- Native **Floating Mini-Player** (`P` / PiP button) with Hyprland floating + pin support on Linux.
- Multi-server failover, Quick Connect login, SyncPlay (Watch Party), and automatic Jellyfin playback progress reporting.

## Keyboard Shortcuts
- `Space` / `K`: Play / Pause
- `ArrowLeft` / `ArrowRight`: Seek `-10s` / `+10s` (configurable)
- `ArrowUp` / `ArrowDown`: Volume `+5%` / `-5%`
- `M`: Mute / Unmute
- `F`: Toggle Fullscreen
- `P`: Toggle Floating Mini-Player
- `A` / `S` (`C`): Audio / Subtitles
- `I`: Playback Statistics HUD
- `Escape`: Close overlay / Exit player

## Building from Source
Clone both repositories as siblings:
```bash
git clone https://github.com/axtentz/jellyx.tv-smartv.git jellyx-smarttv
git clone https://github.com/axtentz/jellyx.tv-desktop.git jellyxtv-escritorio
cd jellyxtv-escritorio
npm --prefix frontend ci && npm --prefix frontend run build
cargo run -p jellyxtv-escritorio
```
