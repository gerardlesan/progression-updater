# Changelog

All notable user-facing changes to Progression Updater are documented here.

## Unreleased

### Added
- Native Linux GPUI Kit desktop interface in dark mode with a pinkish-purple accent.
- Live Steam Workshop diff against the 3 default Progression collections (configurable in Settings, with recursive sub-collection expansion and dead-item filtering).
- Hover and click-to-pin 25–30% right-hand mod preview sidebar displaying thumbnails, descriptions, sizes, update dates, versions, dependencies, and Workshop links.
- Right-column selection checkboxes with click, drag-paint, `Shift+Click` range selection, Select All, and per-mod Hide with a top **Hidden** dropdown.
- Top **Disabled** dropdown listing all installed-but-inactive mods on disk with one-click Re-enable and Workshop links.
- Bottom-left **Apply** button with live Steam download progress fill and a celebratory **"Done!"** spark burst animation, atomic per-mod commit on partial failure, and automatic `ModsConfig.xml` backups with `loadAfter`/`loadBefore` anchor insertion.
- In-app **Entire List** popup with instant fuzzy search over all active mods, Workshop links, Disable controls (with Core/DLC protection), and a matching preview sidebar.
- In-app **Recent Additions/Removals** popup grouping updates into timestamped Update Blocks with whole-block and per-mod cherry-pick rollback.
- Bottom-right **Launch RimWorld** button launching RimWorld directly through Steam, plus live Steam / RimWorld / RimSort runtime guards.
