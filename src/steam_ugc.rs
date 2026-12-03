use crate::app_meta::RIMWORLD_APP_ID;
use crate::local_mods::find_about_xml;
use anyhow::{Context, Result, anyhow, bail};
use libloading::{Library, Symbol};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

// Steam EItemState bitflags
pub const ITEM_STATE_SUBSCRIBED: u32 = 1;
pub const ITEM_STATE_INSTALLED: u32 = 4;
pub const ITEM_STATE_NEEDS_UPDATE: u32 = 8;
pub const ITEM_STATE_DOWNLOADING: u32 = 16;
pub const ITEM_STATE_DOWNLOAD_PENDING: u32 = 32;

type InitFlatFn = unsafe extern "C" fn(*mut c_char) -> c_int;
type SteamUgcAccessorFn = unsafe extern "C" fn() -> *mut c_void;
type SubscribeFn = unsafe extern "C" fn(*mut c_void, u64) -> u64;
type UnsubscribeFn = unsafe extern "C" fn(*mut c_void, u64) -> u64;
type DownloadItemFn = unsafe extern "C" fn(*mut c_void, u64, bool) -> bool;
type GetItemStateFn = unsafe extern "C" fn(*mut c_void, u64) -> u32;
type GetItemDownloadInfoFn = unsafe extern "C" fn(*mut c_void, u64, *mut u64, *mut u64) -> bool;
type RunCallbacksFn = unsafe extern "C" fn();
type ShutdownFn = unsafe extern "C" fn();

/// Discovers the exported `SteamAPI_SteamUGC_vNNN` symbol from `libsteam_api.so`
/// by parsing the ELF64 `.dynsym` + `.dynstr` sections directly (no external `nm`).
pub fn discover_steam_ugc_symbol(so_path: &Path) -> Result<String> {
    let bytes = fs::read(so_path)
        .with_context(|| format!("failed reading {}", so_path.display()))?;
    if let Some(sym) = parse_elf64_dynsym_for_ugc(&bytes) {
        return Ok(sym);
    }
    bail!(
        "could not locate SteamAPI_SteamUGC_v* symbol in {}",
        so_path.display()
    )
}

fn parse_elf64_dynsym_for_ugc(data: &[u8]) -> Option<String> {
    // Check ELF64 little-endian magic
    if data.len() < 64 || &data[0..4] != b"\x7fELF" || data[4] != 2 || data[5] != 1 {
        return None;
    }
    let e_shoff = u64::from_le_bytes(data[40..48].try_into().ok()?) as usize;
    let e_shentsize = u16::from_le_bytes(data[58..60].try_into().ok()?) as usize;
    let e_shnum = u16::from_le_bytes(data[60..62].try_into().ok()?) as usize;

    if e_shoff == 0 || e_shentsize < 64 || e_shnum == 0 {
        return None;
    }

    let section_header = |idx: usize| -> Option<&[u8]> {
        let start = e_shoff.checked_add(idx.checked_mul(e_shentsize)?)?;
        let end = start.checked_add(e_shentsize)?;
        data.get(start..end)
    };

    const SHT_DYNSYM: u32 = 11;
    let mut best: Option<String> = None;

    for i in 0..e_shnum {
        let sh = section_header(i)?;
        let sh_type = u32::from_le_bytes(sh[4..8].try_into().ok()?);
        if sh_type != SHT_DYNSYM {
            continue;
        }
        let sh_offset = u64::from_le_bytes(sh[24..32].try_into().ok()?) as usize;
        let sh_size = u64::from_le_bytes(sh[32..40].try_into().ok()?) as usize;
        let sh_link = u32::from_le_bytes(sh[40..44].try_into().ok()?) as usize;
        let sh_entsize = u64::from_le_bytes(sh[56..64].try_into().ok()?) as usize;
        if sh_entsize < 24 {
            continue;
        }

        let str_sh = section_header(sh_link)?;
        let str_off = u64::from_le_bytes(str_sh[24..32].try_into().ok()?) as usize;
        let str_size = u64::from_le_bytes(str_sh[32..40].try_into().ok()?) as usize;
        let strtab = data.get(str_off..str_off.checked_add(str_size)?)?;

        let count = sh_size / sh_entsize;
        for sym_idx in 0..count {
            let off = sh_offset + sym_idx * sh_entsize;
            let sym = data.get(off..off + sh_entsize)?;
            let st_name = u32::from_le_bytes(sym[0..4].try_into().ok()?) as usize;
            if st_name >= strtab.len() {
                continue;
            }
            let rest = &strtab[st_name..];
            let nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
            if let Ok(name) = std::str::from_utf8(&rest[..nul])
                && name.starts_with("SteamAPI_SteamUGC_v")
            {
                if best.as_deref().map_or(true, |prev| name > prev) {
                    best = Some(name.to_string());
                }
            }
        }
    }

    best
}

pub struct SteamUgcSession {
    _lib: Library,
    ugc_ptr: *mut c_void,
    subscribe_fn: SubscribeFn,
    unsubscribe_fn: UnsubscribeFn,
    download_fn: DownloadItemFn,
    get_state_fn: GetItemStateFn,
    get_download_info_fn: GetItemDownloadInfoFn,
    run_callbacks_fn: RunCallbacksFn,
    shutdown_fn: ShutdownFn,
}

impl SteamUgcSession {
    pub fn open(so_path: &Path) -> Result<Self> {
        if !so_path.is_file() {
            bail!("libsteam_api.so not found at {}", so_path.display());
        }

        // Steamworks requires SteamAppId in the process environment before SteamAPI_InitFlat.
        // SAFETY: Called only on the single sync worker thread before SteamAPI_InitFlat.
        unsafe {
            std::env::set_var("SteamAppId", RIMWORLD_APP_ID.to_string());
            std::env::set_var("SteamGameId", RIMWORLD_APP_ID.to_string());
        }

        let ugc_symbol = discover_steam_ugc_symbol(so_path).unwrap_or_else(|_| {
            // Fallback probe
            "SteamAPI_SteamUGC_v021".to_string()
        });

        let lib = unsafe {
            Library::new(so_path)
                .with_context(|| format!("failed dlopen({})", so_path.display()))?
        };

        let init_flat: InitFlatFn = unsafe {
            let s: Symbol<InitFlatFn> = lib
                .get(b"SteamAPI_InitFlat\0")
                .context("missing SteamAPI_InitFlat")?;
            *s
        };

        let mut err_buf = [0 as c_char; 1024];
        let rc = unsafe { init_flat(err_buf.as_mut_ptr()) };
        if rc != 0 {
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            bail!("SteamAPI_InitFlat failed (code {rc}): {msg}");
        }

        let ugc_ptr = unsafe {
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let primary = CString::new(ugc_symbol.as_str())?;
            if let Ok(acc) = lib.get::<SteamUgcAccessorFn>(primary.as_bytes_with_nul()) {
                ptr = (*acc)();
            }
            if ptr.is_null() {
                // Probe version range as a fallback
                for ver in (14..=25).rev() {
                    let cand = CString::new(format!("SteamAPI_SteamUGC_v{ver:03}"))?;
                    if let Ok(acc) = lib.get::<SteamUgcAccessorFn>(cand.as_bytes_with_nul()) {
                        let p = (*acc)();
                        if !p.is_null() {
                            ptr = p;
                            break;
                        }
                    }
                }
            }
            if ptr.is_null() {
                if let Ok(shutdown) = lib.get::<ShutdownFn>(b"SteamAPI_Shutdown\0") {
                    (*shutdown)();
                }
                return Err(anyhow!(
                    "could not acquire ISteamUGC pointer via {ugc_symbol}"
                ));
            }
            ptr
        };

        let subscribe_fn: SubscribeFn = unsafe {
            *lib.get::<SubscribeFn>(b"SteamAPI_ISteamUGC_SubscribeItem\0")
                .context("missing SubscribeItem")?
        };
        let unsubscribe_fn: UnsubscribeFn = unsafe {
            *lib.get::<UnsubscribeFn>(b"SteamAPI_ISteamUGC_UnsubscribeItem\0")
                .context("missing UnsubscribeItem")?
        };
        let download_fn: DownloadItemFn = unsafe {
            *lib.get::<DownloadItemFn>(b"SteamAPI_ISteamUGC_DownloadItem\0")
                .context("missing DownloadItem")?
        };
        let get_state_fn: GetItemStateFn = unsafe {
            *lib.get::<GetItemStateFn>(b"SteamAPI_ISteamUGC_GetItemState\0")
                .context("missing GetItemState")?
        };
        let get_download_info_fn: GetItemDownloadInfoFn = unsafe {
            *lib.get::<GetItemDownloadInfoFn>(b"SteamAPI_ISteamUGC_GetItemDownloadInfo\0")
                .context("missing GetItemDownloadInfo")?
        };
        let run_callbacks_fn: RunCallbacksFn = unsafe {
            *lib.get::<RunCallbacksFn>(b"SteamAPI_RunCallbacks\0")
                .context("missing SteamAPI_RunCallbacks")?
        };
        let shutdown_fn: ShutdownFn = unsafe {
            *lib.get::<ShutdownFn>(b"SteamAPI_Shutdown\0")
                .context("missing SteamAPI_Shutdown")?
        };

        Ok(Self {
            _lib: lib,
            ugc_ptr,
            subscribe_fn,
            unsubscribe_fn,
            download_fn,
            get_state_fn,
            get_download_info_fn,
            run_callbacks_fn,
            shutdown_fn,
        })
    }

    pub fn pump_callbacks(&self, total: Duration) {
        let end = Instant::now() + total;
        while Instant::now() < end {
            unsafe { (self.run_callbacks_fn)() };
            thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn tick_callbacks(&self) {
        unsafe { (self.run_callbacks_fn)() };
    }

    pub fn subscribe_sequential(&self, workshop_id: u64) {
        unsafe {
            (self.subscribe_fn)(self.ugc_ptr, workshop_id);
        }
        self.pump_callbacks(Duration::from_millis(1500));
    }

    pub fn unsubscribe_sequential(&self, workshop_id: u64) {
        unsafe {
            (self.unsubscribe_fn)(self.ugc_ptr, workshop_id);
        }
        self.pump_callbacks(Duration::from_millis(600));
    }

    pub fn trigger_download(&self, workshop_id: u64) -> bool {
        unsafe { (self.download_fn)(self.ugc_ptr, workshop_id, true) }
    }

    pub fn item_state(&self, workshop_id: u64) -> u32 {
        unsafe { (self.get_state_fn)(self.ugc_ptr, workshop_id) }
    }

    pub fn download_info(&self, workshop_id: u64) -> Option<(u64, u64)> {
        let mut downloaded = 0u64;
        let mut total = 0u64;
        let ok = unsafe {
            (self.get_download_info_fn)(
                self.ugc_ptr,
                workshop_id,
                &mut downloaded as *mut u64,
                &mut total as *mut u64,
            )
        };
        if ok && total > 0 {
            Some((downloaded, total))
        } else {
            None
        }
    }

    /// Waits for a subscribed Workshop item to finish downloading and appear on disk with About.xml.
    pub fn wait_for_install<F>(
        &self,
        workshop_id: u64,
        workshop_content_dir: &Path,
        timeout: Duration,
        mut on_progress: F,
    ) -> Result<()>
    where
        F: FnMut(f32, Option<(u64, u64)>),
    {
        let mod_dir = workshop_content_dir.join(workshop_id.to_string());
        let start = Instant::now();
        let mut retried_subscribe = false;

        loop {
            self.tick_callbacks();
            let state = self.item_state(workshop_id);
            let dl = self.download_info(workshop_id);

            let is_downloading =
                (state & (ITEM_STATE_DOWNLOADING | ITEM_STATE_DOWNLOAD_PENDING)) != 0;
            let is_installed = (state & ITEM_STATE_INSTALLED) != 0
                && (state & ITEM_STATE_NEEDS_UPDATE) == 0
                && !is_downloading;

            if let Some((got, tot)) = dl {
                let frac = (got as f32 / tot.max(1) as f32).clamp(0.0, 0.99);
                on_progress(frac, Some((got, tot)));
            } else if is_installed {
                on_progress(0.95, None);
            }

            if find_about_xml(&mod_dir).is_some() && !is_downloading {
                on_progress(1.0, dl);
                return Ok(());
            }

            // If after 10s Steam still doesn't think we're subscribed, retry once.
            if !retried_subscribe
                && start.elapsed() > Duration::from_secs(10)
                && (state & ITEM_STATE_SUBSCRIBED) == 0
            {
                retried_subscribe = true;
                self.subscribe_sequential(workshop_id);
                let _ = self.trigger_download(workshop_id);
            } else if start.elapsed() > Duration::from_secs(4)
                && !is_downloading
                && (state & ITEM_STATE_INSTALLED) == 0
            {
                let _ = self.trigger_download(workshop_id);
            }

            if start.elapsed() > timeout {
                bail!(
                    "timed out waiting for Steam to download Workshop item {workshop_id} (state=0x{state:x})"
                );
            }

            thread::sleep(Duration::from_millis(200));
        }
    }

    /// Waits for an unsubscribed Workshop item to lose the subscribed flag cleanly.
    /// Steam often delays deleting the on-disk folder until after the Steamworks session
    /// closes, so once `!still_subscribed` has held steady for 1.5s (past any initial
    /// subscription-list sync), we return immediately instead of waiting out the full
    /// timeout for Steam's background folder garbage-collector.
    pub fn wait_for_uninstall(
        &self,
        workshop_id: u64,
        workshop_content_dir: &Path,
        timeout: Duration,
    ) -> Result<()> {
        let mod_dir = workshop_content_dir.join(workshop_id.to_string());
        let start = Instant::now();
        let mut unsubscribed_since: Option<Instant> = None;
        let mut retried = false;

        loop {
            self.tick_callbacks();
            let state = self.item_state(workshop_id);
            let still_subscribed = (state & ITEM_STATE_SUBSCRIBED) != 0;

            if !still_subscribed {
                if !mod_dir.exists() {
                    return Ok(());
                }
                let since = *unsubscribed_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(1500) {
                    return Ok(());
                }
            } else {
                unsubscribed_since = None;
            }

            // If Steam's initial subscription-list sync raced and re-flipped the item
            // back to subscribed, retry once after 4s instead of waiting 8s.
            if !retried && start.elapsed() > Duration::from_secs(4) && still_subscribed {
                retried = true;
                self.unsubscribe_sequential(workshop_id);
            }

            if start.elapsed() > timeout {
                if !still_subscribed {
                    return Ok(());
                }
                bail!(
                    "timed out waiting for Steam to unsubscribe Workshop item {workshop_id} (state=0x{state:x})"
                );
            }

            thread::sleep(Duration::from_millis(150));
        }
    }
}

impl Drop for SteamUgcSession {
    fn drop(&mut self) {
        self.pump_callbacks(Duration::from_secs(1));
        unsafe {
            (self.shutdown_fn)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn discovers_ugc_symbol_from_installed_rimworld_if_present() {
        let paths = Config::default().resolve_paths();
        if paths.steam_api_so_path.is_file() {
            let sym = discover_steam_ugc_symbol(&paths.steam_api_so_path).unwrap();
            assert!(
                sym.starts_with("SteamAPI_SteamUGC_v"),
                "unexpected symbol {sym}"
            );
        }
    }
}
