use crate::app_meta::RIMWORLD_APP_ID;
use anyhow::{Context, Result};
use std::fs;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeGuardStatus {
    pub steam_running: bool,
    pub rimworld_running: bool,
    pub rimsort_running: bool,
}

impl RuntimeGuardStatus {
    pub fn probe() -> Self {
        let mut steam_running = false;
        let mut rimworld_running = false;
        let mut rimsort_running = false;

        let Ok(entries) = fs::read_dir("/proc") else {
            return Self {
                steam_running: false,
                rimworld_running: false,
                rimsort_running: false,
            };
        };

        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let proc_dir = entry.path();
            let comm = fs::read_to_string(proc_dir.join("comm"))
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let cmdline = fs::read(proc_dir.join("cmdline"))
                .map(|bytes| {
                    bytes
                        .split(|&b| b == 0)
                        .filter_map(|s| std::str::from_utf8(s).ok())
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_ascii_lowercase()
                })
                .unwrap_or_default();

            if comm == "steam"
                || comm == "steamwebhelper"
                || cmdline.contains("/ubuntu12_32/steam")
                || cmdline.contains("/steamwebhelper")
            {
                steam_running = true;
            }
            if comm.contains("rimworld")
                || cmdline.contains("rimworldlinux")
                || cmdline.contains("rimworldwin64")
            {
                rimworld_running = true;
            }
            if comm.contains("rimsort") || cmdline.contains("rimsort") {
                rimsort_running = true;
            }
        }

        Self {
            steam_running,
            rimworld_running,
            rimsort_running,
        }
    }

    pub fn can_sync_steam(&self) -> bool {
        self.steam_running && !self.rimworld_running && !self.rimsort_running
    }

    pub fn can_edit_mods_config(&self) -> bool {
        !self.rimworld_running && !self.rimsort_running
    }

    pub fn block_reason_for_sync(&self) -> Option<String> {
        if self.rimworld_running {
            Some("RimWorld is running — close it before applying changes".into())
        } else if self.rimsort_running {
            Some("RimSort is running — close it before applying changes".into())
        } else if !self.steam_running {
            Some("Steam is not running — open Steam to apply Workshop changes".into())
        } else {
            None
        }
    }

    pub fn block_reason_for_config(&self) -> Option<String> {
        if self.rimworld_running {
            Some("RimWorld is running — close it before toggling mods".into())
        } else if self.rimsort_running {
            Some("RimSort is running — close it before toggling mods".into())
        } else {
            None
        }
    }
}

pub fn launch_rimworld(steam_bin: &str) -> Result<()> {
    let uri = format!("steam://rungameid/{RIMWORLD_APP_ID}");
    Command::new(steam_bin)
        .arg(&uri)
        .env_remove("SteamAppId")
        .env_remove("SteamGameId")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed launching RimWorld via `{steam_bin} {uri}`"))?;
    Ok(())
}

pub fn open_external_url(url: &str) -> Result<()> {
    Command::new("xdg-open")
        .arg(url)
        .env_remove("SteamAppId")
        .env_remove("SteamGameId")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed opening URL `{url}` via xdg-open"))?;
    Ok(())
}

pub fn open_local_folder(path: &std::path::Path) -> Result<()> {
    Command::new("xdg-open")
        .arg(path)
        .env_remove("SteamAppId")
        .env_remove("SteamGameId")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed opening folder `{}` via xdg-open", path.display()))?;
    Ok(())
}
