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
}

impl AppDirs {
    pub fn discover() -> Result<Self> {
        let config_base = dirs::config_dir().context("could not resolve XDG config directory")?;
        let data_base = dirs::data_local_dir().context("could not resolve XDG data directory")?;
        let cache_base = dirs::cache_dir().context("could not resolve XDG cache directory")?;

        let config_dir = config_base.join(APP_SLUG);
        let data_dir = data_base.join(APP_SLUG);
        let backups_dir = data_dir.join("backups");
        let cache_dir = cache_base.join(APP_SLUG);
        let thumbnails_dir = cache_dir.join("thumbnails");

        Ok(Self {
            config_dir,
            data_dir,
            backups_dir,
            cache_dir,
            thumbnails_dir,
        })
    }

    pub fn from_root(root: &Path) -> Self {
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        let backups_dir = data_dir.join("backups");
        let cache_dir = root.join("cache");
        let thumbnails_dir = cache_dir.join("thumbnails");
        Self {
            config_dir,
            data_dir,
            backups_dir,
            cache_dir,
            thumbnails_dir,
        }
    }

    pub fn ensure_all(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        fs::create_dir_all(&self.data_dir)?;
        fs::create_dir_all(&self.backups_dir)?;
        fs::create_dir_all(&self.cache_dir)?;
        fs::create_dir_all(&self.thumbnails_dir)?;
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
        self.cache_dir.join("metadata.json")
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
    #[serde(default)]
    pub steam_api_so_path: Option<PathBuf>,
    #[serde(default)]
    pub steam_bin: Option<String>,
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
            steam_api_so_path: None,
            steam_bin: None,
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
        crate::atomic_fs::atomic_write(&path, json.as_bytes(), true)
            .with_context(|| format!("failed writing config at {}", path.display()))?;
        Ok(())
    }

    pub fn resolve_paths(&self) -> ResolvedPaths {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let steam_root = detect_steam_root(&home);

        let rimworld_dir = self
            .rimworld_dir
            .clone()
            .unwrap_or_else(|| steam_root.join("steamapps/common/RimWorld"));

        let mods_config_path = self.mods_config_path.clone().unwrap_or_else(|| {
            home.join(".config/unity3d/Ludeon Studios/RimWorld by Ludeon Studios/Config/ModsConfig.xml")
        });

        let workshop_content_dir = self.workshop_content_dir.clone().unwrap_or_else(|| {
            steam_root.join(format!("steamapps/workshop/content/{RIMWORLD_APP_ID}"))
        });

        let local_mods_dir = self
            .local_mods_dir
            .clone()
            .unwrap_or_else(|| rimworld_dir.join("Mods"));

        let data_dir = rimworld_dir.join("Data");

        let steam_api_so_path = self
            .steam_api_so_path
            .clone()
            .unwrap_or_else(|| rimworld_dir.join("libsteam_api.so"));

        let steam_bin = self
            .steam_bin
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "steam".to_string());

        ResolvedPaths {
            mods_config_path,
            workshop_content_dir,
            local_mods_dir,
            rimworld_data_dir: data_dir,
            rimworld_dir,
            steam_api_so_path,
            steam_bin,
        }
    }
}

fn detect_steam_root(home: &Path) -> PathBuf {
    let candidates = [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
    ];
    for candidate in &candidates {
        if candidate.join("steamapps").exists() {
            return candidate.clone();
        }
    }
    candidates[0].clone()
}

#[derive(Debug, Clone)]
pub struct ResolvedPaths {
    pub mods_config_path: PathBuf,
    pub workshop_content_dir: PathBuf,
    pub local_mods_dir: PathBuf,
    pub rimworld_data_dir: PathBuf,
    pub rimworld_dir: PathBuf,
    pub steam_api_so_path: PathBuf,
    pub steam_bin: String,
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

        let mut cfg = Config::default();
        cfg.collection_ids = vec![123, 456];
        cfg.mods_config_path = Some(PathBuf::from("/tmp/custom/ModsConfig.xml"));
        cfg.save(&dirs).unwrap();

        let reloaded = Config::load(&dirs).unwrap();
        assert_eq!(reloaded, cfg);

        let resolved = reloaded.resolve_paths();
        assert_eq!(
            resolved.mods_config_path,
            PathBuf::from("/tmp/custom/ModsConfig.xml")
        );
    }
}
