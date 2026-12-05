<div align="center">

<img src="assets/icons/progressionupdticon-128.png" width="96" height="96" alt="Progression Updater icon">

# Progression: Updater

**Keep RimWorld's Progression modpack in sync in place — without redownloading your mod list, breaking your save, or losing personal mods.**

[![Release](https://img.shields.io/github/v/release/gerardlesan/progression-updater?style=flat-square&label=Release&color=6e7681)](https://github.com/gerardlesan/progression-updater/releases)
[![Linux](https://img.shields.io/badge/Linux-AppImage%20%7C%20tar.gz-FCC624?style=flat-square&logo=linux&logoColor=black)](https://github.com/gerardlesan/progression-updater/releases)
[![Windows](https://img.shields.io/badge/Windows-Installer-0078D6?style=flat-square&logo=windows&logoColor=white)](https://github.com/gerardlesan/progression-updater/releases)
[![Rust + GPUI](https://img.shields.io/badge/Built%20with-Rust%20%2B%20GPUI-CE422B?style=flat-square&logo=rust&logoColor=white)](#installation)
[![License: MIT](https://img.shields.io/badge/License-MIT-3b82f6?style=flat-square)](LICENSE)

[Install](#installation) · [Highlights](#highlights) · [Views](#views) · [Removal Safety](#removal-safety) · [Shortcuts](#shortcuts--controls) · [Paths](#paths--cli)

<br>

<img src="assets/screenshots/delta.png" width="860" alt="Progression Updater Delta tab simulating a 14-mod update with pending additions, 4-tier removal safety ratings checked against Starlance.rws, selected download size, and the Removal safety preview card">

<sub><em>Simulated pack update in <strong>Delta</strong> — additions and removals side by side, 4-tier removal safety checked against <code>Starlance.rws</code>, download totals, and concrete save-entity evidence in the preview pane.</em></sub>

</div>

---

## Highlights

<table>
<tr>
<td width="50%" valign="top">

**Live Workshop Diff**
Compares the Progression Steam Workshop collections (including nested sub-collections, configurable in **Settings**) against your active mods. Unlisted pack items stay protected from false removals, and missing-on-disk entries are flagged cleanly.

</td>
<td width="50%" valign="top">

**4-Layer Removal Safety**
Rates every pending or hidden removal (`Safe` → `Unsafe`) using reverse `About.xml` and `.NET` dependency checks, active-version XML/CIL scanning, live `.rws` save cross-referencing, and author notes.

</td>
</tr>
<tr>
<td width="50%" valign="top">

**Safe In-Place Steam Sync**
Pipelined subscribe/unsubscribe via RimWorld's local Steamworks library (`libsteam_api.so` / `steam_api64.dll`) with live progress, atomic per-mod commits, rotating `ModsConfig.xml` backups, and native RimWorld load-order insertion.

</td>
<td width="50%" valign="top">

**Full Control & Rollback**
Hide changes you want skipped, disable mods without re-triggering additions, fuzzy-search 1,500+ active mods, undo/redo edits, and roll back entire update blocks or individual mods — even re-downloading deleted Workshop mods.

</td>
</tr>
<tr>
<td width="50%" valign="top">

**Launch Directly Into a Save**
Opt into the tiny local helper mod (`ProgressionUpdaterAutoload`) from **Settings** to add a save-picker popover to **Launch RimWorld** — boot straight into any `.rws` colony without enabling Dev Mode.

</td>
<td width="50%" valign="top">

**Native Speed, Zero Idle CPU**
Written in Rust with GPUI: parallel local scans, gzip-compressed metadata caching, on-demand previews, and a dark metallic interface built for 1,500+ mod lists on both Linux and Windows.

</td>
</tr>
</table>

---

## Views

<table>
<tr>
<td width="50%" valign="top">
<img src="assets/screenshots/hidden.png" alt="Hidden tab showing set-aside additions and kept removals with live removal safety analysis">
<br>
<strong>Hidden</strong> — Set aside additions (like large soundtracks) or personal removals so they stay out of <em>Apply</em>. Still-active removals keep live save-safety checks and can be restored to Delta anytime.
</td>
<td width="50%" valign="top">
<img src="assets/screenshots/disabled.png" alt="Disabled tab listing installed inactive mods with Pack badges, metadata, and clickable dependencies">
<br>
<strong>Disabled</strong> — Installed mods inactive in <code>ModsConfig.xml</code>. Disabling a pack mod keeps it on disk so it is never re-offered as an addition; re-enable with automatic load-order placement or delete permanently.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<img src="assets/screenshots/entire-list.png" alt="Entire List modal with instant fuzzy search across active mods in load order">
<br>
<strong>Entire List (<code>Ctrl+F</code>)</strong> — Instant fuzzy search across your full active load order with Core/DLC protection, Pack badges, missing-on-disk indicators, clickable dependency pills, and Back/Forward history.
</td>
<td width="50%" valign="top">
<img src="assets/screenshots/recent.png" alt="Recent Additions and Removals modal showing timestamped update blocks with rollback selection">
<br>
<strong>Recent &amp; Rollback (<code>Ctrl+E</code>)</strong> — Every Apply and rollback is grouped into a timestamped block. Select a whole block or cherry-pick individual mods to invert the Steam and <code>ModsConfig.xml</code> change.
</td>
</tr>
</table>

<div align="center">

<img src="assets/screenshots/discovery.png" width="860" alt="Mod Discovery Carousel shown when Delta is empty, with a focused active mod card and preview pane">

<sub><em><strong>Mod Discovery Carousel</strong> (opt-in via <strong>Settings → When Delta is empty</strong>) — browse your active modpack in smooth alternating rows with hover-to-pause, click-to-focus, per-row drag scrubbing, and one-click <strong>Open in Entire List</strong>.</em></sub>

</div>

---

## Removal Safety

Every removal in **Delta** and **Hidden** is evaluated locally against your chosen save file (pick any `.rws` save from the toolbar, or switch to **Static only** when starting a fresh colony):

| Tier | Meaning | Typical Evidence |
| --- | --- | --- |
| **Safe** | Clean to remove mid-save | Runtime / Harmony patches or `ModSettings` only — no save-breaking classes or persistent Defs |
| **Likely Safe** | Minor cleanup on first load | Soft `.NET` compatibility references or one-time auto-cleaned `GameComponent` / load warnings |
| **Risky** | Noticeable mid-save side effects | Transient Def references in your `.rws` save, custom world/map components, or author cautions |
| **Unsafe** | Likely breaks save or load order | Required by staying active mods, active placed entities/hediffs/items, or saved C# entity classes in `.rws` |

---

## Installation

### Linux — Quick Install

```bash
curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh
```

Fetches the latest release and installs the binary, icons, and `.desktop` launcher into `~/.local/`. Re-run anytime to update.

### Downloads

Grab the latest release from the [**Releases**](https://github.com/gerardlesan/progression-updater/releases) page:

| Platform | Package | Notes |
| --- | --- | --- |
| **Linux** | `ProgressionUpdater-x86_64.AppImage` | Universal glibc 2.35+ AppImage; `chmod +x` and run (integrates with AppImageLauncher, works on Arch, Debian, Ubuntu, Fedora, Gentoo, NixOS via `appimage-run`) |
| **Linux** | `progressionupdt-<ver>-linux-x86_64.tar.gz` | Portable archive — extract and run `./install.sh` |
| **Windows** | `progressionupdt-<ver>-windows-x86_64-setup.exe` | Per-user installer (no admin rights required) with Start menu entry; re-run to update |

> [!NOTE]
> **Requirements:** Steam must be running to **Apply** or **Roll back** Workshop changes, and RimWorld / RimSort must be closed before editing `ModsConfig.xml`. Live status indicators in the header warn automatically if anything is blocking.

<details>
<summary><strong>Building from source</strong></summary>

```bash
cargo build --release
```

- **Linux local install:** `./install.sh` (reuses `target/release/progressionupdt` and installs into `~/.local/`)
- **Linux release artifacts:** `./package-appimage.sh` → AppImage + `.tar.gz`
- **Windows installer:** `.\package.ps1` (Rust MSVC + Inno Setup 6) → `.exe` setup

</details>

---

## Shortcuts & Controls

| Input | Action |
| --- | --- |
| `Ctrl+1` / `Ctrl+2` / `Ctrl+3` | Switch between **Delta**, **Hidden**, and **Disabled** |
| `Ctrl+F` / `Ctrl+E` | Open **Entire List** / **Recent & Rollback** |
| `Ctrl+A` | Select or deselect all visible rows |
| `Ctrl+Z` / `Ctrl+Y` | Undo / redo hide, unhide, disable, and re-enable |
| `F5` / `Ctrl+R` | Refresh collections and local state from Steam |
| `Up` / `Down` / `Space` | Navigate rows in the grid and toggle selection |
| `Alt+Left` / `Alt+Right` | Navigate preview Back / Forward history (mouse back/forward buttons also work) |
| Drag checkboxes / `Shift+Click` / Double-click | Paint-select ranges or toggle rows quickly |
| Drag rows onto tabs | Drop Delta rows on **Hidden** to hide, or Hidden rows on **Delta** to restore |
| Right-click any row | Apply, Hide/Unhide, Disable/Re-enable, Delete from disk, Open in Steam, Open folder, or Copy IDs |

---

## Paths & CLI

<details>
<summary><strong>Configuration, state, cache &amp; read-only CLI check</strong></summary>

### Data paths

| Data | Linux | Windows |
| --- | --- | --- |
| Settings (`config.json`) | `~/.config/progressionupdt/` | `%APPDATA%\progressionupdt\` |
| Hidden mods, history, `ModsConfig.xml` backups | `~/.local/share/progressionupdt/` | `%LOCALAPPDATA%\progressionupdt\` |
| Gzipped metadata &amp; thumbnails cache | `~/.cache/progressionupdt/` | `%LOCALAPPDATA%\progressionupdt\` |
| RimWorld `ModsConfig.xml` &amp; `Saves/` | `~/.config/unity3d/Ludeon Studios/…` | `%USERPROFILE%\AppData\LocalLow\Ludeon Studios\…` |

### Read-only CLI check

Print the live collection diff, active/disabled/hidden counts, and removal safety ratings to the terminal without modifying anything:

```bash
progressionupdt --check
```

</details>

---

## Maintenance & License

Progression Updater is actively maintained for ongoing RimWorld updates, Progression collection changes, Steam updates, and Linux/Windows releases. Bug reports and pull requests are welcome.

<sub>Progression Updater is an unofficial community tool and is not affiliated with, endorsed by, or sponsored by Ferny, the Progression Modpack, Ludeon Studios, or Valve / Steam. Licensed under the <a href="LICENSE">MIT License</a>.</sub>
