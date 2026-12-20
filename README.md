<div align="center">

<img src="assets/icons/progressionupdticon-128.png" width="96" height="96" alt="Progression Updater icon">

# Progression: Updater

Updates RimWorld's Progression modpack in place, so you don't have to resubscribe to the whole collection or lose the mods you added yourself.

[![Release](https://img.shields.io/github/v/release/gerardlesan/progression-updater?style=flat-square&label=Release&color=6e7681)](https://github.com/gerardlesan/progression-updater/releases)
[![Linux](https://img.shields.io/badge/Linux-AppImage%20%7C%20tar.gz-FCC624?style=flat-square&logo=linux&logoColor=black)](https://github.com/gerardlesan/progression-updater/releases)
[![Windows](https://img.shields.io/badge/Windows-Installer-0078D6?style=flat-square&logo=windows&logoColor=white)](https://github.com/gerardlesan/progression-updater/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-3b82f6?style=flat-square)](LICENSE)

<img src="assets/screenshots/delta.png" width="860" alt="Delta tab with pending additions and removals, each removal rated for save safety, and the preview pane explaining one rating">

</div>

## What it does

When the Progression collections on the Steam Workshop change, the app shows how they differ from your mod list: the mods the pack added and the mods it dropped. You choose which changes to apply. It then subscribes and unsubscribes through Steam, updates `ModsConfig.xml`, and puts new mods in the right spot in your load order.

- It follows the Progression collections, sub-collections included. You can change which collections it follows in **Settings**.
- Your own mods are left alone. A mod only shows up as a removal if the pack dropped it. Mods that are unlisted on the Workshop but still in the collection are kept.
- New and re-enabled mods are placed using the same `About.xml` rules RimWorld uses: dependencies, `loadAfter` and `loadBefore`.
- `ModsConfig.xml` is backed up before every change. The two newest backups are kept.
- If some downloads fail, only the mods that worked are written. The rest stay checked so you can try again.
- Every update is recorded. You can roll back a whole update or single mods later, which re-downloads Workshop mods that were removed.
- Optionally, a small helper mod lets **Launch RimWorld** start straight into a save you pick, without Dev Mode.

## Keeping mods updated

Steam updates Workshop mods lazily, and with a pack this size some can stay outdated for months. Turn on **Settings → Keep mods updated automatically** (it's off by default) and the app has Steam download the newest version of every outdated Workshop mod:

- when the app opens,
- when Steam starts while the app is open,
- right before **Launch RimWorld** starts the game.

A mod counts as outdated when Steam's own records or the Steam Workshop say a newer version exists than the one on disk. RimWorld itself is launched through Steam, which installs a pending RimWorld update first. If RimWorld is set to a beta branch instead of stable, the app tells you so.

## Is it safe to remove mid-save?

Each pending removal is checked against the save you're playing. Pick a `.rws` file in the toolbar, or choose **Static only** if you're starting a new colony. The check looks at which active mods depend on it (declared, or built on its defs and code), what your save actually contains and where, and any notes from the mod author. Only what nothing else provides counts: a def that another active mod or the base game also ships stays loaded. Floors, stone, ore, biomes and roofs are read from the save's compressed map and world grids too.

Every removal gets one of four ratings:

- **Safe**: nothing in your save depends on it and no active mod needs it. At most a one-time warning on the first load.
- **Likely safe**: it could leave things in a save, but yours has none of them. At most your policies, stockpile filters or another mod's records name its items, and those entries are dropped on load.
- **Risky**: your pawns would lose its traits, hediffs, genes or abilities, or only far-away world pawns and quests hold its things. Also when the save can't settle it, as for a mod that adds parts to existing bodies.
- **Unsafe**: another active mod needs it, or your world contains its items, buildings, floors, biomes, races or pieces of an ideoligion. Removing it will probably break the save.

The preview pane shows what each rating is based on.

## Tabs and windows

### Delta

The screenshot at the top. Pending additions and removals: check the ones you want and press **Apply**.

### Hidden

<img src="assets/screenshots/hidden.png" width="860" alt="Hidden tab with set-aside additions and kept removals">

Changes you've set aside, like a big soundtrack you don't want, or a removal you'd rather not make. They stay out of **Apply**. Removals here still get safety ratings, and you can move them back to Delta at any time.

### Disabled

<img src="assets/screenshots/disabled.png" width="860" alt="Disabled tab listing installed mods that are not active">

Installed mods that aren't active. Disabling a pack mod keeps it on disk, so it won't come back as an addition. You can re-enable it, and it goes back into the load order on its own, or delete it.

### Entire List (`Ctrl+F`)

<img src="assets/screenshots/entire-list.png" width="860" alt="Entire List window with fuzzy search over the active load order">

Fuzzy search over your whole active load order, with clickable dependencies and back and forward history.

### Recent (`Ctrl+E`)

<img src="assets/screenshots/recent.png" width="860" alt="Recent window with past updates grouped by time">

Every update and rollback, grouped by when it happened. Select a whole update or single mods to undo them.

### Discovery

<img src="assets/screenshots/discovery.png" width="860" alt="Discovery carousel showing active mods in scrolling rows">

When Delta is empty, it can show your active mods in a scrolling carousel instead (**Settings → When Delta is empty**). Hover a row to stop it, drag it to scrub through, and click a card to see that mod.

## Install

### Linux

```bash
curl -fsSL https://raw.githubusercontent.com/gerardlesan/progression-updater/main/install.sh | sh
```

This downloads the latest release and installs the app, its icon and a launcher entry under `~/.local/`. Run it again to update.

You can also download one of these from [Releases](https://github.com/gerardlesan/progression-updater/releases):

- `ProgressionUpdater-x86_64.AppImage` runs on any distro with glibc 2.35 or newer. Make it executable and run it. On NixOS, use `appimage-run`.
- `progressionupdt-<version>-linux-x86_64.tar.gz`: extract it and run `./install.sh`.

### Windows

Download `progressionupdt-<version>-windows-x86_64-setup.exe` from [Releases](https://github.com/gerardlesan/progression-updater/releases) and run it. It installs for your user only, so no admin rights are needed, and adds a Start menu entry. Run a newer installer to update.

### Before you apply

- Steam has to be running to apply or roll back.
- RimWorld and RimSort have to be closed, because the app edits `ModsConfig.xml`.

The header tells you when one of these is in the way.

### Build from source

```bash
cargo build --release
```

- Linux: `./install.sh` installs that build under `~/.local/`.
- Linux packages: `./package-appimage.sh` makes the AppImage and the `.tar.gz`.
- Windows: `.\package.ps1` makes the installer. It needs Rust with MSVC and Inno Setup 6.

## Keyboard and mouse

- `Ctrl+1`, `Ctrl+2`, `Ctrl+3`: Delta, Hidden, Disabled
- `Ctrl+F`: Entire List
- `Ctrl+E`: Recent
- `Ctrl+A`: select or deselect all visible rows
- `Ctrl+Z` and `Ctrl+Y`: undo and redo hiding, unhiding, disabling and re-enabling
- `F5` or `Ctrl+R`: refresh from Steam
- `Up`, `Down` and `Space`: move through rows and check them
- `Alt+Left` and `Alt+Right`, or the mouse's back and forward buttons: preview history
- Drag across checkboxes or `Shift+Click` to select a range.
- Drag rows onto a tab: Delta rows dropped on Hidden are hidden, Hidden rows dropped on Delta come back.
- Right-click a row for the rest: apply, hide, disable, delete from disk, open in Steam, open its folder, copy IDs.

## Where things are kept

On Linux:

- Settings: `~/.config/progressionupdt/`
- Hidden mods, history and backups: `~/.local/share/progressionupdt/`
- Cache: `~/.cache/progressionupdt/`
- RimWorld's `ModsConfig.xml` and saves: `~/.config/unity3d/Ludeon Studios/…`

On Windows:

- Settings: `%APPDATA%\progressionupdt\`
- Hidden mods, history, backups and cache: `%LOCALAPPDATA%\progressionupdt\`
- RimWorld's `ModsConfig.xml` and saves: `%USERPROFILE%\AppData\LocalLow\Ludeon Studios\…`

To print the differences, safety ratings, outdated mods and RimWorld's branch in a terminal without changing anything:

```bash
progressionupdt --check
```

## License

MIT, see [LICENSE](LICENSE). Bug reports and pull requests are welcome.

This is an unofficial tool, not affiliated with Ferny, the Progression modpack, Ludeon Studios or Valve.
