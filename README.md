# Progression Updater

A fast native Linux desktop app (Rust + GPUI Kit) for keeping your RimWorld **Progression** Steam Workshop modpack up to date in-place—without redownloading existing mods or losing your personal mods.

## Features

- **Live Collection Diff**: Compares the 3 Progression Steam Workshop collections (configurable in Settings) against your active Workshop mods and highlights `+` Additions and `−` Removals.
- **Fast Multi-Select**: Toggle mods via the right-side checkbox column with click, drag-paint, `Shift+Click` range selection, or **Select All**.
- **Live Preview Sidebar**: Pass over any mod (or click to pin) to inspect its Workshop thumbnail, formatted description, file size, last update date, dependencies, and warnings.
- **Hidden & Disabled Dropdowns**: Hide personal mods or unwanted pack additions from the main list and Select All; browse and re-enable any installed-but-inactive mod on disk from the top **Disabled** dropdown.
- **In-Place Apply with Live Progress**: Talks directly to your running Steam client via RimWorld's `libsteam_api.so` with real download progress, automatic `ModsConfig.xml` backups, `loadAfter`/`loadBefore` anchor insertion, and celebratory sparks on completion.
- **Entire List (Fuzzy Search)**: Browse and fuzzy-search all active mods (~1,500+) in an in-app popup with quick Workshop links and safe **Disable** (Core & DLCs protected).
- **Recent Additions / Removals**: Roll back an entire Update Block or cherry-pick individual mods right inside the app.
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
