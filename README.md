# Progression Updater

A fast native desktop app for Linux and Windows (Rust + GPUI Kit) for keeping your RimWorld **Progression** Steam Workshop modpack up to date in-place—without redownloading existing mods or losing your personal mods.

## Features

![Progression Updater](assets/screenshot.png)

- **Live Collection Diff**: Compares the 3 Progression Steam Workshop collections (configurable in Settings) against your active Workshop mods. Additions show a green plus, removals a red minus, each with a soft glow of its color from the row's edge.
- **A real grid**: Title, author, size and update date in sortable columns (click a header).
- **Delta / Hidden / Disabled tabs**: The pill selector at the top switches views. Select rows and press the toolbar icon to hide, unhide or re-enable them, or drag them onto the Hidden (or Delta) tab. Hidden changes are never part of Apply.
- **Fast Multi-Select**: Click, drag down the checkbox column, `Shift+Click` for a range, or the header checkbox (`Ctrl+A`) for everything.
- **Undo**: `Ctrl+Z` and `Ctrl+Y` (or `Ctrl+Shift+Z`) undo and redo hiding, unhiding, disabling and re-enabling.
- **Live Preview**: Hover any mod (or click its row to pin it) to see its Workshop thumbnail, description, size, update date, versions, dependencies and warnings.
- **In-Place Apply with Live Progress**: Talks directly to your running Steam client via RimWorld's Steamworks library (`libsteam_api.so` / `steam_api64.dll`) with real download progress, automatic `ModsConfig.xml` backups, `loadAfter`/`loadBefore` anchor insertion, and celebratory sparks on completion.
- **Entire List (Fuzzy Search)**: Browse and fuzzy-search all active mods (~1,500+) in the same grid, and disable a selection (Core & DLCs protected). `Ctrl+F` opens it.
- **Recent Additions / Removals**: Roll back an entire Update Block or cherry-pick individual mods right inside the app (`Ctrl+E`).
- **Launch RimWorld**: Launch directly via Steam from the bottom-right button.

## Building & Installing (Linux)

```bash
cd progressionupdt
./install.sh
```

Or run directly from source:

```bash
cargo run --release
```

## Installing (Windows)

Download `progressionupdt-<version>-windows-x86_64-setup.exe` from the release and open it. It installs for your user only (no admin rights) and adds a Start menu entry; run it again to update. Uninstall from Settings → Apps.

To build the installer yourself: install Rust (MSVC toolchain) and Inno Setup 6, then run `.\package.ps1`.

## Configuration & Data Paths

| | Linux | Windows |
| --- | --- | --- |
| Settings (`config.json`) | `~/.config/progressionupdt/` | `%APPDATA%\progressionupdt\` |
| Hidden mods, history, backups | `~/.local/share/progressionupdt/` | `%LOCALAPPDATA%\progressionupdt\` |
| Workshop metadata & thumbnails | `~/.cache/progressionupdt/` | `%LOCALAPPDATA%\progressionupdt\` |
| RimWorld's `ModsConfig.xml` | `~/.config/unity3d/Ludeon Studios/…` | `%USERPROFILE%\AppData\LocalLow\Ludeon Studios\…` |

Steam and RimWorld are found automatically (Steam's registry entry and `libraryfolders.vdf` on Windows); override any path in Settings.
