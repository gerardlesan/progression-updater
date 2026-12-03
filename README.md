# Progression Updater

A fast native Linux desktop app (Rust + GPUI Kit) for keeping your RimWorld **Progression** Steam Workshop modpack up to date in-place—without redownloading existing mods or losing your personal mods.

## Features

![Progression Updater](assets/screenshot.png)

- **Live Collection Diff**: Compares the 3 Progression Steam Workshop collections (configurable in Settings) against your active Workshop mods. Additions show a green plus, removals a red minus, each with a soft glow of its color from the row's edge.
- **A real grid**: Title, author, size and update date in sortable columns (click a header).
- **Delta / Hidden / Disabled tabs**: The pill selector at the top switches views. Select rows and press the toolbar icon to hide, unhide or re-enable them, or drag them onto the Hidden (or Delta) tab. Hidden changes are never part of Apply.
- **Fast Multi-Select**: Click, drag down the checkbox column, `Shift+Click` for a range, or the header checkbox (`Ctrl+A`) for everything.
- **Undo**: `Ctrl+Z` and `Ctrl+Y` (or `Ctrl+Shift+Z`) undo and redo hiding, unhiding, disabling and re-enabling.
- **Live Preview**: Hover any mod (or click its row to pin it) to see its Workshop thumbnail, description, size, update date, versions, dependencies and warnings.
- **In-Place Apply with Live Progress**: Talks directly to your running Steam client via RimWorld's `libsteam_api.so` with real download progress, automatic `ModsConfig.xml` backups, `loadAfter`/`loadBefore` anchor insertion, and celebratory sparks on completion.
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

## Configuration & Data Paths

- Settings: `~/.config/progressionupdt/config.json`
- Hidden mods & Update Block history: `~/.local/share/progressionupdt/`
- Cached Workshop metadata & thumbnails: `~/.cache/progressionupdt/`
