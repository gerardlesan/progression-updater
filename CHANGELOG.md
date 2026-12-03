# Changelog

All notable user-facing changes to Progression Updater are documented here.

## 0.1 - 2026-12-03

Install: download `progressionupdt-0.1-linux-x86_64.sh` and run `bash progressionupdt-0.1-linux-x86_64.sh`. Needs Linux x86_64 with Vulkan, Steam and RimWorld.

### Added
- Native Linux GPUI Kit desktop interface with a metallic dark theme: graphite surfaces, white text, a centered silver Apply button and chrome-gradient icons.
- Additions show a green plus and removals a red minus, with their color glowing in from the row's left edge.
- Column grid (change, title, author, size, updated, and more per view) with click-to-sort headers and a select-all checkbox in the header.
- Pill tab selector switching between **Delta**, **Hidden** and **Disabled**; drag rows onto the Hidden tab to hide them, or onto Delta to bring them back.
- Hide, unhide, disable and re-enable act on the selection from one toolbar icon, and `Ctrl+Z` / `Ctrl+Y` undo and redo them.
- Keyboard shortcuts: `Ctrl+A` select all, `Ctrl+1`–`3` switch tabs, `Ctrl+F` Entire List, `Ctrl+E` Recent, `F5` refresh.
- Motion that confirms what happened: sliding tab indicator, pulsing tab counts, checkbox pops, rows flashing where they land, toasts with Undo, a morphing Apply button with a sheen while syncing.
- The Progression Modpack emblem as the app icon.
- Live Steam Workshop diff against the 3 default Progression collections (configurable in Settings, with recursive sub-collection expansion and dead-item filtering).
- Hover and click-to-pin 25–30% right-hand mod preview sidebar displaying thumbnails, descriptions, sizes, update dates, versions, dependencies, and Workshop links.
- Right-column selection checkboxes with click, drag-paint and `Shift+Click` range selection.
- Bottom-left **Apply** button with live Steam download progress fill and a **"Done!"** spark burst, atomic per-mod commit on partial failure, and automatic `ModsConfig.xml` backups with `loadAfter`/`loadBefore` anchor insertion.
- In-app **Entire List** popup with instant fuzzy search over all active mods in the same grid, disabling the selection (Core/DLC protected), and a matching preview pane.
- In-app **Recent Additions/Removals** popup grouping updates into timestamped Update Blocks with whole-block and per-mod cherry-pick rollback.
- Popups block the window underneath, so the main list cannot be clicked or hovered while one is open.
- When your mods cannot be read (for example RimWorld is not where expected), the list says why and offers Settings and Try again.
- Bottom-right **Launch RimWorld** button launching RimWorld directly through Steam, plus live Steam / RimWorld / RimSort runtime guards.

First release.
