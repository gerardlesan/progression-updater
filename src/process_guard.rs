use crate::app_meta::RIMWORLD_APP_ID;
use anyhow::{Context, Result};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeGuardStatus {
    pub steam_running: bool,
    pub rimworld_running: bool,
    pub rimsort_running: bool,
}

impl RuntimeGuardStatus {
    pub fn probe() -> Self {
        let mut status = Self {
            steam_running: false,
            rimworld_running: false,
            rimsort_running: false,
        };
        for (comm, cmdline) in running_processes() {
            if comm == "steam"
                || comm == "steamwebhelper"
                || cmdline.contains("/ubuntu12_32/steam")
                || cmdline.contains("/steamwebhelper")
            {
                status.steam_running = true;
            }
            if comm.contains("rimworld")
                || cmdline.contains("rimworldlinux")
                || cmdline.contains("rimworldwin64")
            {
                status.rimworld_running = true;
            }
            if comm.contains("rimsort") || cmdline.contains("rimsort") {
                status.rimsort_running = true;
            }
        }
        status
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

/// Lowercased (process name, command line) of every running process.
#[cfg(not(windows))]
fn running_processes() -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())))
        .map(|entry| {
            let proc_dir = entry.path();
            let comm = std::fs::read_to_string(proc_dir.join("comm"))
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let cmdline = std::fs::read(proc_dir.join("cmdline"))
                .map(|bytes| {
                    bytes
                        .split(|&b| b == 0)
                        .filter_map(|s| std::str::from_utf8(s).ok())
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_ascii_lowercase()
                })
                .unwrap_or_default();
            (comm, cmdline)
        })
        .collect()
}

/// Lowercased (image name without `.exe`, image name) of every running process.
#[cfg(windows)]
fn running_processes() -> Vec<(String, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    // SAFETY: plain Win32 snapshot walk; `entry.dwSize` is set as the API requires.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut entry) != 0;
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let exe = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
            let comm = exe.strip_suffix(".exe").unwrap_or(&exe).to_string();
            out.push((comm, exe));
            ok = Process32NextW(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
    }
    out
}

/// A `Command` that never flashes a console window on Windows.
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// This program's own executable, to re-run it as a helper process.
/// `/proc/self/exe` still works after `install.sh` replaced the file on disk.
#[cfg(not(windows))]
pub fn own_exe() -> Result<std::path::PathBuf> {
    Ok("/proc/self/exe".into())
}
#[cfg(windows)]
pub fn own_exe() -> Result<std::path::PathBuf> {
    std::env::current_exe().context("could not locate the running executable")
}

#[cfg(not(windows))]
const OPENER: &str = "xdg-open";
// Explorer hands URLs to the default browser and opens folders in a window.
#[cfg(windows)]
const OPENER: &str = "explorer";

pub fn launch_rimworld(steam_bin: &str) -> Result<()> {
    let uri = format!("steam://rungameid/{RIMWORLD_APP_ID}");
    hidden_command(steam_bin)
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

/// `SteamAppId` / `SteamGameId` as Steam set them for the game, read before
/// `steam_ugc::init_steam_app_id_env` overwrites them, so `--prelaunch` hands
/// the game exactly the environment Steam gave it.
#[derive(Debug, Clone, Default)]
pub struct SteamLaunchEnv {
    app_id: Option<std::ffi::OsString>,
    game_id: Option<std::ffi::OsString>,
}

impl SteamLaunchEnv {
    pub fn capture() -> Self {
        Self {
            app_id: std::env::var_os("SteamAppId"),
            game_id: std::env::var_os("SteamGameId"),
        }
    }

    fn apply(&self, cmd: &mut Command) {
        for (key, value) in [("SteamAppId", &self.app_id), ("SteamGameId", &self.game_id)] {
            match value {
                Some(v) => cmd.env(key, v),
                None => cmd.env_remove(key),
            };
        }
    }
}

/// Runs the game command Steam handed to `--prelaunch`. On Linux the wrapper
/// becomes the game (same process), so Steam tracks it as if launched directly.
#[cfg(not(windows))]
pub fn run_game(command: &[String], env: &SteamLaunchEnv) -> i32 {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..]);
    env.apply(&mut cmd);
    let err = cmd.exec();
    eprintln!("could not start `{}`: {err}", command[0]);
    127
}
// Windows has no exec: run the game as a child and pass its exit code on.
#[cfg(windows)]
pub fn run_game(command: &[String], env: &SteamLaunchEnv) -> i32 {
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..]);
    env.apply(&mut cmd);
    match cmd.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 127,
    }
}

/// A desktop notification, for the windowless `--prelaunch` wrapper. Best effort.
#[cfg(not(windows))]
pub fn notify_desktop(summary: &str, body: &str) {
    let _ = hidden_command("notify-send")
        .args(["--app-name", crate::app_meta::APP_NAME, summary, body])
        .env_remove("LD_PRELOAD")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}
// No notifier ships with Windows that a console-less process can call simply;
// the wrapper's log file (`prelaunch.log`) records the same lines.
#[cfg(windows)]
pub fn notify_desktop(_summary: &str, _body: &str) {}

pub fn open_steam_uri(steam_bin: &str, uri: &str) -> Result<()> {
    hidden_command(steam_bin)
        .arg(uri)
        .env_remove("SteamAppId")
        .env_remove("SteamGameId")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            hidden_command(OPENER)
                .arg(uri)
                .env_remove("SteamAppId")
                .env_remove("SteamGameId")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        })
        .with_context(|| format!("failed opening `{uri}` via `{steam_bin}` or `{OPENER}`"))?;
    Ok(())
}

pub fn open_url(steam_bin: &str, url: &str) -> Result<()> {
    if url.starts_with("steam://") {
        open_steam_uri(steam_bin, url)
    } else {
        open_external_url(url)
    }
}

pub fn open_external_url(url: &str) -> Result<()> {
    hidden_command(OPENER)
        .arg(url)
        .env_remove("SteamAppId")
        .env_remove("SteamGameId")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed opening URL `{url}` via {OPENER}"))?;
    Ok(())
}

pub fn open_local_folder(path: &std::path::Path) -> Result<()> {
    hidden_command(OPENER)
        .arg(path)
        .env_remove("SteamAppId")
        .env_remove("SteamGameId")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed opening folder `{}` via {OPENER}", path.display()))?;
    Ok(())
}
