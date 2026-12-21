# Changelog

All notable user-facing changes to Progression Updater are documented here.

## 1.13 - 2026-12-21

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.13-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.13-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Fixed
- Multi-mod Steam updates no longer falsely mark rate-limited queued mods as already current (and suppress them for the session) before Steam gets a chance to retrigger them, and an active download timing out no longer cascades to siblings earlier in the batch.
- Corrupt `hidden.json`, `history.json`, or metadata cache files are now quarantined to `*.corrupt-<timestamp>` instead of being silently overwritten, and filesystem read errors stop sync/delete instead of wiping history.
- Preview banners load ahead of background carousel thumbnails, refresh cleanly after disk cache pruning, keep removal safety reports when jumping via a dependency pill, and no longer stutter on synchronous disk checks.
- Right-clicking an unselected row now replaces the selection with that row instead of adding to the previous selection, and the **Settings** empty-delta dropdown stays anchored to its button regardless of layout changes.
- Installing or removing the built-in autoload helper mod keeps the Disabled list in sync immediately without needing a full refresh, two distinct mods sharing a display name no longer hide each other's dependency warnings, and mods whose `ModsConfig.xml` entry uses a `_steam` suffix variant now match their installed `About.xml` and dependency checks cleanly.
- Removal safety reports now surface exact filenames for unreadable `.dll` assemblies and unreadable or malformed `LoadFolders.xml` / `Defs/` / `Patches/` XML files consistently across save-scanned and static-only modes (including across distinct load folders), warn explicitly if a selected `.rws` save cannot be read instead of silently falling back, and XML comments inside `ModsConfig.xml` or `About.xml` tags no longer split mod IDs or names.
- Load-order placement now matches `_steam`-suffixed package IDs consistently across `ModsConfig.xml`, `loadAfter`/`loadBefore`, and `ferny.loadthemlast` rules, ignores stale hints from disabled mods, and exposes non-mutating conflict detection.
- Automatic and piggybacked Steam mod updates no longer retry blindly or sleep when Steamworks is unavailable, no longer drop update summaries on partial Apply failures, wait for Steam to settle before piggybacking, and filtered selection counts/toolbars/context menus now count only visible selected rows.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.12...v1.13

## 1.12 - 2026-12-20

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.12-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.12-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Changed
- The **Apply** button's progress bar (Apply, Rollback, Delete permanently and automatic mod updates) and the loading bar now show real progress: big downloads count for more than small ones, the bar keeps moving smoothly while Steam works instead of jumping and freezing, it never runs ahead of what is under way or goes backwards, and it only reaches 100% once the job is done. Estimates improve as the app learns how long each step takes on your PC.
- **Launch RimWorld** starts a closed Steam silently in the tray instead of opening its window, and with automatic mod updates on it updates the mods through Steam first, then opens the game.
- Removal safety ratings now weigh where in your save a mod's content sits: things in your world (caravans included) stay Unsafe, traits, hediffs, genes and abilities your pawns would lose are Risky, and things held only by far-away world pawns or quests are Risky.

### Fixed
- A launch that never turns into a running RimWorld (a broken launch-options wrapper, say) now shows an error after 90 seconds instead of silently doing nothing.
- A mod whose items only show up in your settings or another mod's records (food, outfit and drug policies, stockpile and bill filters, research progress, Vanilla Trading Expanded's price tables) is no longer rated Unsafe; those entries are just dropped on load.
- Defs that another active mod or the base game also provides no longer count against removing a mod, since they stay loaded.
- A mod that ships its own copy of a shared library such as Harmony no longer looks required by every mod using that library.
- Compatibility content that only loads alongside a mod no longer makes that mod look required by the mod carrying it.
- Ratings now catch what they missed: ideoligion icons in use; floors, natural stone, ore, biomes, roofs and deep-drill resources in use (read from the save's compressed map and world grids); Humanoid Alien Races races; buildings and other things saved under a mod's own subclasses; mods whose defs inherit from or use another mod's defs and code without declaring it; and mods that add parts to existing bodies.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.11...v1.12

## 1.11 - 2026-12-09

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.11-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.11-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Fixed
- Applying multiple additions no longer times out queued downloads when Steam spends longer than three minutes downloading or validating an earlier mod, no longer preempts an active Steam download with repeated high-priority retrigger calls, waits briefly after Steam initialization so Steam's initial subscription-list sync cannot revert or collide with early subscribe/unsubscribe calls, and defers cleaning up leftover unsubscribed mod folders until after the Steam session finishes so Steam's delta chunk reader never hits missing files mid-download.
- **Recent Additions/Removals**, **Settings**, and **Delete permanently** now share one popup window shell with crisp minimal mouse-wheel smoothing and a vertical scrollbar that only appears when content overflows, and **Recent Additions/Removals** no longer squishes or clips update blocks and their mod lists.
- Rounded corners are smooth everywhere: the green and red change washes in **Recent Additions/Removals**, popup headers and footers, the **Launch RimWorld** split button's hover halves, the **Apply** progress fill and sheens, and the loading bar no longer show a square corner poking past the rounded border.
- The **Mod Discovery** carousel now caches shaped card text lines, batches per-frame thumbnail cache lookups with precomputed keys, warms one off-screen texture per frame, and uses a smoother non-creeping step curve so cards glide evenly without 1-pixel stepping or frame hitches.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.10...v1.11

## 1.10 - 2026-12-07

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.10-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.10-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Fixed
- A second copy of a pack mod that uses the same package ID (such as a fork that took over the original's ID) now shows in the Delta as a duplicate rated Safe, and removing it unsubscribes only that copy, so the pack's copy stays enabled instead of being switched off with it.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.9...v1.10

## 1.9 - 2026-12-07

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.9-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.9-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Changed
- Installations, removals, and permanent Workshop deletions now subscribe and unsubscribe concurrently in batches with real Steam completion tracking instead of sleeping sequentially between mods, and removals run alongside installations in the same pass.
- Automatic mod updates now compare Workshop content manifests to skip description-only edits that previously caused 8-second stalls, reuse fresh metadata and recent clean checks before **Launch RimWorld**, and run alongside **Apply** in one Steam session when both are due.
- Mod folder deletions now run in the background and config/history saves are batched per tick instead of rewriting on every individual mod.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.8...v1.9

## 1.8 - 2026-12-06

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.8-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.8-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Added
- **Keep mods updated automatically** in **Settings** (off by default): has Steam download the newest version of every outdated Workshop mod when the app opens, when Steam starts, and right before **Launch RimWorld**, so the game starts with current mods.
- Launching tells you when Steam will install a RimWorld update first, and warns when RimWorld is on a beta branch instead of stable.
- `--check` also lists outdated Workshop mods and RimWorld's build and branch.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.7...v1.8

## 1.7 - 2026-12-05

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.7-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.7-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Fixed
- **Launch RimWorld** and **Launch into save** work again after an Apply, Rollback or Workshop delete. Before, Steam kept counting RimWorld as running until Progression Updater was closed, so launches failed silently.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.6...v1.7

## 1.6 - 2026-12-05

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.6-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.6-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Changed
- Steam Workshop links (preview button, right-click menu, and dependency links) now open directly in the Steam client instead of the web browser.
- **When Delta is empty** now defaults to **None** (the mod discovery carousel is opt-in from **Settings**).
- Dragging in the mod discovery carousel now scrubs and coasts only the individual row under the cursor, and moving rows brake to a stop with weighted friction when hovered or selected.
- Increased card separation in the discovery carousel and made the gaps between cards behave as true empty space (clean unfocus when passing between cards, no dragging or selecting from gaps).
- The **Launch into save** popover now lists saves oldest-to-newest with the latest (or pinned safety) save pinned at the bottom closest to the cursor, displays each save's local timestamp, and uses a tighter width so long names truncate cleanly.

### Fixed
- Eliminated the small late rounding jump at the end of discovery carousel thumbnail focus and selection animations while keeping expansion smooth.
- Save discovery now skips backup `.rws` files (such as `*.orig.<timestamp>.rws` and `*.bak.rws`) in both the launch save menu and the removal safety save picker.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.5...v1.6

## 1.5 - 2026-12-05

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.5-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.5-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Added
- **Mod discovery carousel** shown in **Delta** when no additions or removals are pending: adaptive rows of rounded active mod cards stepping smoothly in alternating left and right directions with side fadeaways, automatic silver spotlighting into the preview pane, hover-to-pause (on that row) and preview, click-to-focus (pausing all rows with a brighter metallic glow, smooth dimming of other cards, and two-click switching), horizontal drag scrubbing with coasting momentum, and compressed cached card and banner thumbnails.
- **Open in Entire List** button in the preview pane to jump straight from a discovered mod to its row in **Entire List**.
- **When Delta is empty** dropdown in **Settings** (`Mod discovery carousel` by default, or `None`).
- Optional **Launch into save** local helper mod (`ProgressionUpdaterAutoload`, default off) that can be installed and uninstalled from **Settings** to boot RimWorld directly into a chosen `.rws` save without enabling Dev Mode.
- When the helper mod is installed, the **Launch RimWorld** button gains an outlined up-arrow segment (and right-click support) that opens a save-launch menu with the latest / active removal-safety save first.

### Changed
- Centered **Everything is up to date** and the active mod count right above the carousel, and removed the empty preview prompt when no mod is available to select.

### Fixed
- Hovering mods (in the carousel or any list) no longer stutters while large preview images load; the preview banner now uses a smaller cached copy.
- The discovery carousel stops drawing while the window is in the background, a dialog is open, or a mod is selected, instead of keeping a CPU core busy.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.4...v1.5

## 1.4 - 2026-12-04

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.4-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.4-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Added
- Sortable **Safety** column in **Delta** (for pending removals) and **Hidden** (for removals still active in `ModsConfig.xml`) with a 4-tier indicator (`Safe`, `Likely Safe`, `Risky`, `Unsafe`) using bold labels over four progressive dots.
- 4-layer local removal safety analysis combining reverse `About.xml` and `.NET` `AssemblyRef` dependency checks (distinguishing hard type-inheritance crashes from soft compat hooks), active-version `LoadFolders.xml` / XML Def & Patch / ECMA-335 DLL & CIL `Scribe_*` scanning, automatic `.rws` save-file cross-referencing against your newest RimWorld save, and author-intent detection.
- Toolbar save picker in **Delta** and **Hidden** to switch which `.rws` save is checked or toggle **Static only** mode for new colonies.
- Detailed hover tooltip on every Safety indicator and a **Removal safety** card in the Preview pane explaining the exact deciding reason and concrete evidence (active save entity counts, staying dependents, one-time component warnings, and author notes).

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.3...v1.4

## 1.3 - 2026-12-04

Install: on Linux, run `curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh` (or download `ProgressionUpdater-x86_64.AppImage` / `progressionupdt-1.3-linux-x86_64.tar.gz`). On Windows, download and run `progressionupdt-1.3-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Added
- One-line Linux installer command (`curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh`) that fetches the latest release and installs into `~/.local/`.

### Changed
- Compress the Workshop metadata cache with gzip (`metadata.json.gz`), shrinking it by ~67% on disk while transparently migrating existing uncompressed `metadata.json` caches.

**Full changelog:** https://github.com/gerardlesan/progression-updater/compare/v1.2...v1.3

## 1.2 - 2026-12-04

Install: on Linux, download `ProgressionUpdater-x86_64.AppImage` (`chmod +x` and run, or integrate with AppImageLauncher) or extract `progressionupdt-1.2-linux-x86_64.tar.gz` and run `./install.sh` (Ubuntu 22.04 / glibc 2.35 build for Arch, Debian 12+, Ubuntu 22.04+, Fedora, Gentoo, NixOS, and more). On Windows, download and open `progressionupdt-1.2-windows-x86_64-setup.exe` (Windows 10/11 x64, per-user, no admin rights). Both need Steam and RimWorld.

### Added
- Universal Linux AppImage (`ProgressionUpdater-x86_64.AppImage`) built against glibc 2.35 with bundled XKB/XCB helper libraries, embedded icons, and a versionless `.desktop` entry for clean AppImageLauncher integration.
- Portable Linux archive (`progressionupdt-1.2-linux-x86_64.tar.gz`) bundled with `install.sh`, `.desktop` entry, and icons.
- Automated GitHub Actions release workflow (`.github/workflows/release.yml`) building all three deliverables on every `v*` tag: Linux AppImage, Linux `.tar.gz`, and Windows `.exe` installer.
- MIT license (`LICENSE`).

## 1.1 - 2026-12-04

Install: on Windows, download `progressionupdt-1.1-windows-x86_64-setup.exe` and open it (Windows 10 or 11, x64; no admin rights needed). On Linux, download `progressionupdt-1.1-linux-x86_64.sh` and run `bash progressionupdt-1.1-linux-x86_64.sh` (x86_64 with Vulkan). Both need Steam and RimWorld.

### Added
- Windows support: a per-user installer with a Start menu entry, Steam and RimWorld found in any Steam library, and the same features as on Linux.

### Changed
- Reworked the Apply **"Done!"** completion animation: replaced the reversing `bounce()` curve (which shrank the checkmark back to `0×0` and left `"Done!"` off-center) with a pop-and-settle checkmark, centered non-wrapping layout, smooth fade-in, and one-shot metallic gleam sweep.
- Pipelined multi-mod installs, removals, and permanent Workshop deletes: subscriptions and unsubscriptions still pace safely so Steam never drops requests, while downloads and uninstall settling now overlap concurrently across the entire batch with live aggregate progress and immediate per-mod checkpoints.
- Cut steady-state and multi-refresh RAM usage (~17–29 MB lower heap across refreshes on 1,500+ mod packs) by building mod previews on demand instead of eagerly duplicating preview data for every row, sharing `Arc` metadata and local mod records, streaming `metadata.json` reads/writes, reusing one HTTP client on a bounded 2-thread lazy fetch pool, and bounding decoded preview banners in an LRU image cache.

### Fixed
- Hardened Steamworks FFI and memory safety: moved `SteamAppId`/`SteamGameId` setup to single-threaded startup (scrubbed from child launches), fixed C `bool` FFI ABI return types and error buffer NUL-termination, resolved symbols before initializing Steam with an RAII shutdown guard and resident library handle, used checked arithmetic in the ELF symbol parser, capped thumbnail downloads at 10 MiB, and fixed UTF-8 byte-vs-char indexing when stripping BBCode `[img]` tags.

## 1.0 - 2026-12-03

Install: download `progressionupdt-1.0-linux-x86_64.sh` and run `bash progressionupdt-1.0-linux-x86_64.sh`. Needs Linux x86_64 with Vulkan, Steam and RimWorld.

### Added
- Resolved Workshop author display names on pending additions (matching installed mods' authors first, with a cached Steam miniprofile fallback) so the **Author** column and preview pane fill in immediately.
- Added a confirmation dialog before **Delete permanently from disk**, clearly calling out irreversible deletions for Local mods versus Workshop mods that can be re-downloaded via **Recent**.
- Added keyboard navigation across grids (`Up`/`Down` to step through rows and update the preview, `Space` to toggle selection) and right-click context menu shortcuts for **Open mod folder**, **Copy Workshop ID**, and **Copy Package ID**.
- Made preview **Dependency** pills clickable to jump straight to that dependency (or open its Steam Workshop page if uninstalled), with full **Back / Forward** history supporting mouse Back/Forward buttons, `Alt+Left`/`Alt+Right`, and preview navigation buttons.
- Added total selected download size to the **Delta** toolbar (`N selected · X MB to download`) and missing-on-disk count to the **Entire List** subtitle.

### Changed
- Moved `ModsConfig.xml` backups into `~/.local/share/progressionupdt/backups/` and rotated to keep only the 2 newest backups, keeping RimWorld's `Config/` directory clean.
- Arranged the **Settings** popup into a compact two-column layout that fits cleanly in the window without needing a scrollbar (while retaining scroll support for future settings).
- Guarded `Ctrl+1`–`3` tab shortcuts so tabs cannot switch behind an open modal.
- Startup is dramatically faster on warm caches: local scans run in parallel across CPU cores, `MetadataCache` loads and saves strictly off the UI thread, known live and dead Workshop IDs are reused across launches, and unneeded cached metadata and thumbnails are pruned automatically in the background.
- Replaced 80 ms UI polling with a reactive async channel and on-demand transient timers (0% idle CPU, instant event delivery), cached parsed preview BBCode so preview fades never re-parse descriptions per frame, and patched thumbnail/metadata arrivals in place instead of rebuilding the full 1,500+ mod snapshot.
- Smoothed all UI animations for 100+ fps without increasing durations: GPU scale transform on checkbox toggles, fixed the clamped tab badge pulse animation, removed layout-reflowing margins on modal/toast/empty-state entrances, added a subtle enter animation on context menus, and added a sheen sweep on the loading bar.
- Repositioned **Apply** to the right of **Entire List** and **Recent** on the left side of the bottom bar, with a smaller symmetrical layout placing the selection count directly beside the label.
- Hardened every file write (`config.json`, `hidden.json`, `history.json`, `metadata.json`, `ModsConfig.xml`, and thumbnails) and background job against mid-run closes or forced kills: unique atomic temp files with `fsync`, serialized read-modify-write cache merges, single-flight shutdown-aware background pruning with automatic orphan `.tmp` cleanup, incremental per-mod checkpoints during Apply/Rollback/Delete, and a window-close guard while Steam sync is active.
- Upgraded load-order insertion when adding or re-enabling mods to match RimWorld's native ordering rules: parses version-matched `*ByVersion` blocks plus `forceLoadAfter`/`forceLoadBefore` and `modDependencies`, honors reverse constraints from already-active mods, keeps mods after Core/DLCs and ahead of `ferny.loadthemlast` `<loadLast>` and bottom-tier performance mods, and places mods alphabetically within their topological tier.

### Fixed
- Fixed unlisted or hidden Steam Workshop mods that are still present in the Progression collections (where Steam's anonymous Web API returns `result != 1`) being falsely flagged as Pending Removals and losing their Pack badge.
- Fixed active `ModsConfig.xml` entries whose files are missing from disk (such as unsubscribed mods still referenced in `ModsConfig.xml`) misleadingly displaying a **Local** folder icon in **Entire List**; they now display a warning icon, `"Missing from disk"` source label, and an explanation warning in the preview pane.

**Full changelog:** https://github.com/gerardlesan/aithings/compare/progressionupdt-v0.2...progressionupdt-v1.0

## 0.2 - 2026-12-03

Install: download `progressionupdt-0.2-linux-x86_64.sh` and run `bash progressionupdt-0.2-linux-x86_64.sh`. Needs Linux x86_64 with Vulkan, Steam and RimWorld.

### Added
- Right-click contextual menu on grid rows (auto-selecting the row under the cursor if nothing is selected) to Apply, Hide/Unhide, Disable/Re-enable, or open on Steam Workshop.
- Permanent deletion from disk in the **Disabled** contextual menu: unsubscribes Workshop mods via Steam, deletes their folder, and records a Recent block with the Steam ID so rolling back downloads them again.
- Double-clicking a row selects or deselects it directly.
- Real progress loading bar during startup and refresh instead of placeholder skeleton rows, plus faster 4-way parallel Steam metadata loading.

### Changed
- Realigned the **Apply** button to the left of the bottom bar alongside **Entire List** and **Recent**, flush with the window content.
- Removed the pin icon everywhere: pinning a preview is now implicit, and clicking empty space in a grid column clears the pin.
- Entirely rolled-back update blocks are removed from the **Recent** list once every item in them has been rolled back.
- Confirmed empty delta now displays **"No delta"** with the Delta icon, only after the live Steam check finishes.

### Fixed
- Fixed borders clipping and double-drawing during the **Apply** progress fill and **"Done!"** spark animations.
- Fixed missing **Size** and **Last Updated** values in the main **Delta** list and **Last Updated** in **Entire List** for unlisted/removed Workshop mods and local mods by falling back to Steam's `appworkshop_294100.acf` manifest and disk timestamps.

**Full changelog:** https://github.com/gerardlesan/aithings/compare/progressionupdt-v0.1...progressionupdt-v0.2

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
