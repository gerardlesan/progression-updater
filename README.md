<div align="center">

<img src="assets/icons/progressionupdticon-128.png" width="96" height="96" alt="Progression Updater icon">

# Progression: Updater

**Keep RimWorld's Progression modpack in sync in place — without redownloading your whole mod list or losing personal mods.**

![Linux](https://img.shields.io/badge/Linux-AppImage-FCC624?logo=linux&logoColor=black)
![Windows](https://img.shields.io/badge/Windows-Installer-0078D6?logo=windows&logoColor=white)
![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)

<br>

<img src="assets/screenshot.png" width="820" alt="Progression Updater main window showing pending mod additions and removals alongside the mod preview pane">

</div>

## Overview

Progression Updater is a native desktop app written in Rust for Linux and Windows. It compares the Progression Steam Workshop collections against your currently active RimWorld Workshop mods, shows exactly what was added or dropped, and applies only the changes you select through your local Steam client.

- **Live Collection Diff** — Checks the Progression Workshop collections (configurable in Settings) against your active mods. Additions and removals are clearly marked in a sortable grid.
- **Selective Sync** — Click, drag across checkboxes, `Shift+Click` ranges, or `Ctrl+A` to pick what to apply. Hide mods you never want offered again, or undo/redo (`Ctrl+Z` / `Ctrl+Y`) any hide or disable action.
- **Mod Preview** — Hover or click any mod to inspect its Workshop thumbnail, description, size, last update date, supported versions, and dependencies.
- **Safe In-Place Apply** — Subscribes and unsubscribes via RimWorld's local Steamworks library (`libsteam_api.so` / `steam_api64.dll`) with live download progress, rotating `ModsConfig.xml` backups, and automatic `loadAfter` / `loadBefore` load-order placement.
- **Active Mod Search & Rollback** — Fuzzy-search your entire active mod list (`Ctrl+F`) to disable mods (Core & DLCs protected), or roll back recent update blocks (`Ctrl+E`).

## Installation

### Linux (quick install)

```bash
curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh
```

Downloads the latest release and installs the binary, icons, and `.desktop` launcher into `~/.local/`. Re-run the same command anytime to update.

### Manual downloads

Download the latest release from the [Releases](../../releases) page:

- **Linux (Universal AppImage)** — Download `ProgressionUpdater-x86_64.AppImage`, make it executable (`chmod +x`), and run it. It bundles the desktop entry and icon so tools like **AppImageLauncher** integrate it cleanly into your launcher. Works across Arch, Debian, Ubuntu, Fedora, Gentoo, NixOS (`appimage-run`), and other modern x86_64 distributions.
- **Linux (`.tar.gz`)** — Download `progressionupdt-<version>-linux-x86_64.tar.gz`, extract it, and run `./progressionupdt-*-linux-x86_64/install.sh`.
- **Windows** — Download and run `progressionupdt-<version>-windows-x86_64-setup.exe`. Installs per-user (no admin rights required) with a Start menu entry; re-run to update.

> **Requirement:** Steam must be running to apply or roll back changes, and RimWorld / RimSort must be closed so `ModsConfig.xml` can be updated safely.

### Building from source

```bash
cargo build --release
```

On Linux, `./install.sh` installs the binary, icons, and `.desktop` entry into `~/.local/`, and `./package-appimage.sh` builds both the universal AppImage and `.tar.gz`. On Windows, `.\package.ps1` builds the Inno Setup installer. Pushing a `v*` tag triggers the release workflow to build and attach all three deliverables automatically.

## Usage

1. Launch **Progression Updater** — Steam and RimWorld paths are detected automatically (override them anytime in **Settings**).
2. Review pending additions and removals in the **Delta** tab, or switch to **Hidden** / **Disabled** at the top.
3. Select the mods you want to sync and click **Apply**.
4. Click **Launch RimWorld** when done.

| Shortcut | Action |
| --- | --- |
| `Ctrl+A` | Select / deselect all visible rows |
| `Ctrl+Z` / `Ctrl+Y` | Undo / redo hide, unhide, disable, re-enable |
| `Ctrl+F` | Search all active mods |
| `Ctrl+E` | Open recent updates & rollback |

<details>
<summary>Configuration & data paths</summary>

| | Linux | Windows |
| --- | --- | --- |
| Settings (`config.json`) | `~/.config/progressionupdt/` | `%APPDATA%\progressionupdt\` |
| Hidden mods, history, backups | `~/.local/share/progressionupdt/` | `%LOCALAPPDATA%\progressionupdt\` |
| Workshop metadata & thumbnails | `~/.cache/progressionupdt/` | `%LOCALAPPDATA%\progressionupdt\` |
| RimWorld `ModsConfig.xml` | `~/.config/unity3d/Ludeon Studios/…` | `%USERPROFILE%\AppData\LocalLow\Ludeon Studios\…` |

</details>

## Maintenance

I use Progression Updater myself and am committed to maintaining it for the long run — keeping it compatible with RimWorld, Progression collection changes, Steam updates, and Linux/Windows releases. Bug reports and pull requests are welcome.

## Disclaimer

Progression Updater is an unofficial community tool. It is not affiliated with, endorsed by, or sponsored by Ferny, the Progression Modpack, Ludeon Studios, or Valve / Steam.

## License

Licensed under the [MIT License](LICENSE).
