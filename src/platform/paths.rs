use crate::app_meta::{APP_SLUG, DEFAULT_COLLECTION_IDS, RIMWORLD_APP_ID};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AppDirs {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub thumbnails_dir: PathBuf,
    pub carousel_thumbs_dir: PathBuf,
    /// Mid-size copies of large preview images for the preview pane banner.
    pub banner_thumbs_dir: PathBuf,
}

impl AppDirs {
    pub fn discover() -> Result<Self> {
        let config_base = dirs::config_dir().context("could not resolve the config directory")?;
        let data_base = dirs::data_local_dir().context("could not resolve the data directory")?;
        let cache_base = dirs::cache_dir().context("could not resolve the cache directory")?;
        Ok(Self::from_bases(
            config_base.join(APP_SLUG),
            data_base.join(APP_SLUG),
            cache_base.join(APP_SLUG),
        ))
    }

    pub fn from_root(root: &Path) -> Self {
        Self::from_bases(root.join("config"), root.join("data"), root.join("cache"))
    }

    fn from_bases(config_dir: PathBuf, data_dir: PathBuf, cache_dir: PathBuf) -> Self {
        Self {
            backups_dir: data_dir.join("backups"),
            thumbnails_dir: cache_dir.join("thumbnails"),
            carousel_thumbs_dir: cache_dir.join("carousel_thumbs"),
            banner_thumbs_dir: cache_dir.join("preview_banners"),
            config_dir,
            data_dir,
            cache_dir,
        }
    }

    pub fn ensure_all(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        fs::create_dir_all(&self.data_dir)?;
        fs::create_dir_all(&self.backups_dir)?;
        fs::create_dir_all(&self.cache_dir)?;
        fs::create_dir_all(&self.thumbnails_dir)?;
        fs::create_dir_all(&self.carousel_thumbs_dir)?;
        fs::create_dir_all(&self.banner_thumbs_dir)?;
        Ok(())
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    pub fn hidden_file(&self) -> PathBuf {
        self.data_dir.join("hidden.json")
    }

    pub fn history_file(&self) -> PathBuf {
        self.data_dir.join("history.json")
    }

    pub fn metadata_cache_file(&self) -> PathBuf {
        self.cache_dir.join("metadata.json.gz")
    }

    pub fn legacy_metadata_cache_file(&self) -> PathBuf {
        self.cache_dir.join("metadata.json")
    }
}

/// What the main workspace shows in Delta when no additions or removals are pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmptyDeltaView {
    /// Netflix-style ambient carousel of active mods for mod discoverability.
    Discovery,
    /// Minimal up-to-date status only (no carousel, no preview sidebar).
    #[default]
    None,
}

impl EmptyDeltaView {
    pub const ALL: [Self; 2] = [Self::Discovery, Self::None];

    pub fn label(self) -> &'static str {
        match self {
            Self::Discovery => "Mod discovery carousel",
            Self::None => "None",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Discovery => "Ambient drifting thumbnails of your active mods",
            Self::None => "Minimal no-delta view only",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Config {
    #[serde(default = "default_collection_ids")]
    pub collection_ids: Vec<u64>,
    #[serde(default)]
    pub mods_config_path: Option<PathBuf>,
    #[serde(default)]
    pub workshop_content_dir: Option<PathBuf>,
    #[serde(default)]
    pub local_mods_dir: Option<PathBuf>,
    #[serde(default)]
    pub rimworld_dir: Option<PathBuf>,
    #[serde(default, alias = "steam_api_so_path")]
    pub steam_api_lib_path: Option<PathBuf>,
    #[serde(default)]
    pub steam_bin: Option<String>,
    /// Save-file selection for removal safety checks (`None` = newest `.rws`,
    /// `Some("")` = static-only mode, `Some(file_name)` = specific save).
    #[serde(default)]
    pub safety_save: Option<String>,
    /// What to display in the Delta view when there are no pending changes.
    #[serde(default)]
    pub empty_delta_view: EmptyDeltaView,
    /// Update Workshop mods when the app opens, when Steam starts and before
    /// launching RimWorld from this app. Off until the user turns it on.
    #[serde(default)]
    pub auto_update_mods: bool,
}

fn default_collection_ids() -> Vec<u64> {
    DEFAULT_COLLECTION_IDS.to_vec()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            collection_ids: default_collection_ids(),
            mods_config_path: None,
            workshop_content_dir: None,
            local_mods_dir: None,
            rimworld_dir: None,
            steam_api_lib_path: None,
            steam_bin: None,
            safety_save: None,
            empty_delta_view: EmptyDeltaView::default(),
            auto_update_mods: false,
        }
    }
}

impl Config {
    pub fn load(dirs: &AppDirs) -> Result<Self> {
        let path = dirs.config_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed reading config at {}", path.display()))?;
        let mut cfg: Config = serde_json::from_str(&raw)
            .with_context(|| format!("failed parsing config at {}", path.display()))?;
        if cfg.collection_ids.is_empty() {
            cfg.collection_ids = default_collection_ids();
        }
        Ok(cfg)
    }

    pub fn save(&self, dirs: &AppDirs) -> Result<()> {
        dirs.ensure_all()?;
        let path = dirs.config_file();
        let json = serde_json::to_string_pretty(self)?;
        crate::util::atomic_fs::atomic_write(&path, json.as_bytes(), true)
            .with_context(|| format!("failed writing config at {}", path.display()))?;
        Ok(())
    }

    pub fn resolve_paths(&self) -> ResolvedPaths {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let steam_root = detect_steam_root(&home);

        let rimworld_dir = self
            .rimworld_dir
            .clone()
            .unwrap_or_else(|| find_rimworld_dir(&steam_root));

        let mods_config_path = self
            .mods_config_path
            .clone()
            .unwrap_or_else(|| home.join(MODS_CONFIG_REL));

        // Steam keeps Workshop content in the library that holds the game.
        let workshop_content_dir = self.workshop_content_dir.clone().unwrap_or_else(|| {
            let library = rimworld_dir
                .ancestors()
                .nth(3)
                .filter(|lib| lib.join("steamapps").is_dir())
                .unwrap_or(&steam_root);
            library.join(format!("steamapps/workshop/content/{RIMWORLD_APP_ID}"))
        });

        let local_mods_dir = self
            .local_mods_dir
            .clone()
            .unwrap_or_else(|| rimworld_dir.join("Mods"));

        let data_dir = rimworld_dir.join("Data");

        // RimWorld stores `Saves/*.rws` right beside `Config/ModsConfig.xml` on Linux and Windows.
        let saves_dir = mods_config_path
            .parent()
            .and_then(Path::parent)
            .map(|root| root.join("Saves"))
            .unwrap_or_else(|| home.join("Saves"));

        let steam_api_lib_path = self.steam_api_lib_path.clone().unwrap_or_else(|| {
            STEAM_API_REL
                .iter()
                .map(|rel| rimworld_dir.join(rel))
                .find(|p| p.is_file())
                .unwrap_or_else(|| rimworld_dir.join(STEAM_API_REL[0]))
        });

        let steam_bin = self
            .steam_bin
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_steam_bin(&steam_root));

        // Rebuilt from components so Windows shows `\` throughout (no-op on Linux).
        let native = |p: PathBuf| p.components().collect::<PathBuf>();
        ResolvedPaths {
            mods_config_path: native(mods_config_path),
            saves_dir: native(saves_dir),
            workshop_content_dir: native(workshop_content_dir),
            local_mods_dir: native(local_mods_dir),
            rimworld_data_dir: native(data_dir),
            rimworld_dir: native(rimworld_dir),
            steam_api_lib_path: native(steam_api_lib_path),
            steam_bin,
        }
    }
}

#[cfg(not(windows))]
const MODS_CONFIG_REL: &str =
    ".config/unity3d/Ludeon Studios/RimWorld by Ludeon Studios/Config/ModsConfig.xml";
#[cfg(windows)]
const MODS_CONFIG_REL: &str =
    "AppData/LocalLow/Ludeon Studios/RimWorld by Ludeon Studios/Config/ModsConfig.xml";

/// Where RimWorld ships the Steamworks library, newest layout first.
#[cfg(not(windows))]
pub const STEAM_API_REL: &[&str] = &["libsteam_api.so"];
#[cfg(windows)]
pub const STEAM_API_REL: &[&str] = &[
    "RimWorldWin64_Data/Plugins/x86_64/steam_api64.dll",
    "RimWorldWin64_Data/Plugins/steam_api64.dll",
];

#[cfg(not(windows))]
fn default_steam_bin(_steam_root: &Path) -> String {
    "steam".to_string()
}
#[cfg(windows)]
fn default_steam_bin(steam_root: &Path) -> String {
    steam_root.join("steam.exe").to_string_lossy().into_owned()
}

#[cfg(not(windows))]
fn steam_root_candidates(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
    ]
}
#[cfg(windows)]
fn steam_root_candidates(_home: &Path) -> Vec<PathBuf> {
    // Steam writes its own install path to the registry; `reg` ships with Windows.
    let registry = crate::platform::process::hidden_command("reg")
        .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
        .output()
        .ok()
        .and_then(|out| {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.lines()
                .find_map(|l| l.split_once("REG_SZ").map(|(_, v)| PathBuf::from(v.trim())))
        });
    registry
        .into_iter()
        .chain([PathBuf::from(r"C:\Program Files (x86)\Steam")])
        .collect()
}

fn detect_steam_root(home: &Path) -> PathBuf {
    let candidates = steam_root_candidates(home);
    for candidate in &candidates {
        if candidate.join("steamapps").exists() {
            return candidate.clone();
        }
    }
    candidates[0].clone()
}

/// RimWorld in any Steam library listed in `libraryfolders.vdf`, else the main one.
fn find_rimworld_dir(steam_root: &Path) -> PathBuf {
    let default = steam_root.join("steamapps/common/RimWorld");
    if default.is_dir() {
        return default;
    }
    let vdf = fs::read_to_string(steam_root.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    library_paths(&vdf)
        .into_iter()
        .map(|lib| lib.join("steamapps/common/RimWorld"))
        .find(|dir| dir.is_dir())
        .unwrap_or(default)
}

/// The `"path"` values listed under `libraryfolders` entries in `libraryfolders.vdf`.
fn library_paths(vdf: &str) -> Vec<PathBuf> {
    let root = crate::util::vdf::Vdf::parse(vdf);
    let Some(folders) = root.get("libraryfolders") else {
        return Vec::new();
    };
    folders
        .entries()
        .iter()
        .filter_map(|(_, node)| node.str("path"))
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

#[derive(Debug, Clone)]
pub struct ResolvedPaths {
    pub mods_config_path: PathBuf,
    pub saves_dir: PathBuf,
    pub workshop_content_dir: PathBuf,
    pub local_mods_dir: PathBuf,
    pub rimworld_data_dir: PathBuf,
    pub rimworld_dir: PathBuf,
    pub steam_api_lib_path: PathBuf,
    pub steam_bin: String,
}

impl ResolvedPaths {
    pub fn appworkshop_acf_path(&self) -> PathBuf {
        self.workshop_content_dir
            .parent()
            .and_then(Path::parent)
            .map(|w| w.join(format!("appworkshop_{RIMWORLD_APP_ID}.acf")))
            .unwrap_or_default()
    }

    pub fn appmanifest_path(&self) -> PathBuf {
        self.rimworld_dir
            .parent()
            .and_then(Path::parent)
            .map(|steamapps| steamapps.join(format!("appmanifest_{RIMWORLD_APP_ID}.acf")))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn config_roundtrip_and_overrides() {
        let tmp = tempdir().unwrap();
        let dirs = AppDirs::from_root(tmp.path());

        let loaded_default = Config::load(&dirs).unwrap();
        assert_eq!(loaded_default.collection_ids, DEFAULT_COLLECTION_IDS);
        assert_eq!(loaded_default.empty_delta_view, EmptyDeltaView::None);
        assert!(!loaded_default.auto_update_mods, "automatic updates are opt-in");

        let cfg = Config {
            collection_ids: vec![123, 456],
            mods_config_path: Some(PathBuf::from("/tmp/custom/ModsConfig.xml")),
            empty_delta_view: EmptyDeltaView::Discovery,
            auto_update_mods: true,
            ..Default::default()
        };
        cfg.save(&dirs).unwrap();

        let reloaded = Config::load(&dirs).unwrap();
        assert_eq!(reloaded, cfg);

        let resolved = reloaded.resolve_paths();
        assert_eq!(
            resolved.mods_config_path,
            PathBuf::from("/tmp/custom/ModsConfig.xml")
        );
    }

    #[test]
    fn reads_library_paths_from_vdf() {
        let vdf = r#"
// Steam library registry
"LibraryFolders"
{
	"0" { "path" "C:\\Program Files (x86)\\Steam" } // inline block + comment
	"1"
	{
		"Path"		"D:\\Steam \"Main\""
	}
	"ignored" "not a block"
}"#;
        let paths = library_paths(vdf);
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r#"D:\Steam "Main""#)
            ]
        );
    }
}
