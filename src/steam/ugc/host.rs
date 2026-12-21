use super::elf::{discover_steam_ugc_symbol, discover_steam_utils_symbol};
use super::protocol::{ApiCallKind, ApiCallStatus};
use super::{
    CB_SUBSCRIBE_RESULT, CB_UNSUBSCRIBE_RESULT, DownloadItemFn, ERESULT_OK, GetApiCallResultFn,
    GetItemDownloadInfoFn, GetItemStateFn, InitFlatFn, IsApiCallCompletedFn, LOADED_LIBS,
    PublishedFileSubResult, RunCallbacksFn, ShutdownFn, SteamUgcAccessorFn, SteamUtilsAccessorFn,
    SubscribeFn, UnsubscribeFn,
};
use anyhow::{Context, Result, anyhow, bail};
use libloading::{Library, Symbol};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

fn load_library_resident(so_path: &Path) -> Result<&'static Library> {
    let key = fs::canonicalize(so_path).unwrap_or_else(|_| so_path.to_path_buf());
    let mut cache = LOADED_LIBS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&lib) = cache.get(&key) {
        return Ok(lib);
    }
    let lib = unsafe {
        Library::new(so_path)
            .with_context(|| format!("failed loading {}", so_path.display()))?
    };
    let leaked: &'static Library = Box::leak(Box::new(lib));
    cache.insert(key, leaked);
    Ok(leaked)
}

/// Ensures `SteamAPI_Shutdown` runs if setup fails after `SteamAPI_InitFlat` succeeds.
struct InitShutdownGuard {
    pub(super) shutdown_fn: ShutdownFn,
    armed: bool,
}

impl InitShutdownGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InitShutdownGuard {
    fn drop(&mut self) {
        if self.armed {
            unsafe { (self.shutdown_fn)() };
        }
    }
}

struct SteamUtilsFfi {
    ptr: *mut c_void,
    is_completed_fn: IsApiCallCompletedFn,
    get_result_fn: GetApiCallResultFn,
}

/// Steam starts an asynchronous paginated `Requesting updated subscription list`
/// refresh right after `SteamAPI_InitFlat`. Mutating subscriptions before that
/// refresh finishes races with Steam's pagination, which can revert our first
/// RPCs or even shift page offsets and drop unrelated subscribed mods.
const POST_INIT_SUBSCRIPTION_SETTLE: Duration = Duration::from_millis(2500);

/// The in-process Steamworks connection. It lives only inside the helper child
/// process (`run_host`): Steam counts whichever process calls `SteamAPI_InitFlat`
/// as RimWorld until that process exits, `SteamAPI_Shutdown` notwithstanding, so
/// hosting it in the app itself would block launching RimWorld after any Apply.
pub(super) struct SteamworksHost {
    ugc_ptr: *mut c_void,
    utils: Option<SteamUtilsFfi>,
    subscribe_fn: SubscribeFn,
    unsubscribe_fn: UnsubscribeFn,
    download_fn: DownloadItemFn,
    get_state_fn: GetItemStateFn,
    get_download_info_fn: GetItemDownloadInfoFn,
    run_callbacks_fn: RunCallbacksFn,
    pub(super) shutdown_fn: ShutdownFn,
}

impl SteamworksHost {
    pub(super) fn open(so_path: &Path) -> Result<Self> {
        if !so_path.is_file() {
            bail!("Steamworks library not found at {}", so_path.display());
        }

        let ugc_symbol = discover_steam_ugc_symbol(so_path).unwrap_or_else(|_| {
            "SteamAPI_SteamUGC_v021".to_string()
        });
        let utils_symbol = discover_steam_utils_symbol(so_path);

        let lib = load_library_resident(so_path)?;

        // Resolve ALL required symbols BEFORE calling `SteamAPI_InitFlat` so a missing
        // symbol never leaves Steamworks initialized without a matching `SteamAPI_Shutdown`.
        let init_flat: InitFlatFn = unsafe {
            let s: Symbol<InitFlatFn> = lib
                .get(b"SteamAPI_InitFlat\0")
                .context("missing SteamAPI_InitFlat")?;
            *s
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

        let utils_syms = resolve_optional_utils_syms(lib, utils_symbol.as_deref());
        let ugc_accessor = resolve_ugc_accessor(lib, &ugc_symbol)?;

        let mut err_buf = [0u8; 1024];
        let rc = unsafe { init_flat(err_buf.as_mut_ptr().cast::<c_char>()) };
        if rc != 0 {
            err_buf[1023] = 0;
            let msg = CStr::from_bytes_until_nul(&err_buf)
                .map(|c| c.to_string_lossy().into_owned())
                .unwrap_or_default();
            bail!("SteamAPI_InitFlat failed (code {rc}): {msg}");
        }

        let mut shutdown_guard = InitShutdownGuard {
            shutdown_fn,
            armed: true,
        };

        let ugc_ptr = unsafe { ugc_accessor() };
        if ugc_ptr.is_null() {
            return Err(anyhow!(
                "could not acquire ISteamUGC pointer via {ugc_symbol}"
            ));
        }

        let utils = utils_syms.and_then(|(accessor, is_completed_fn, get_result_fn)| {
            let ptr = unsafe { accessor() };
            (!ptr.is_null()).then_some(SteamUtilsFfi {
                ptr,
                is_completed_fn,
                get_result_fn,
            })
        });

        shutdown_guard.disarm();
        let host = Self {
            ugc_ptr,
            utils,
            subscribe_fn,
            unsubscribe_fn,
            download_fn,
            get_state_fn,
            get_download_info_fn,
            run_callbacks_fn,
            shutdown_fn,
        };
        host.pump_callbacks(POST_INIT_SUBSCRIPTION_SETTLE);
        Ok(host)
    }

    pub(super) fn pump_callbacks(&self, total: Duration) {
        let end = Instant::now() + total;
        while Instant::now() < end {
            unsafe { (self.run_callbacks_fn)() };
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub(super) fn tick_callbacks(&self) {
        unsafe { (self.run_callbacks_fn)() };
    }

    pub(super) fn subscribe_async(&self, workshop_id: u64) -> u64 {
        unsafe { (self.subscribe_fn)(self.ugc_ptr, workshop_id) }
    }

    pub(super) fn unsubscribe_async(&self, workshop_id: u64) -> u64 {
        unsafe { (self.unsubscribe_fn)(self.ugc_ptr, workshop_id) }
    }

    pub(super) fn poll_api_call(&self, handle: u64, kind: ApiCallKind) -> ApiCallStatus {
        let Some(utils) = &self.utils else {
            return ApiCallStatus::Unavailable;
        };
        if handle == 0 {
            return ApiCallStatus::Unavailable;
        }
        let mut failed: u8 = 0;
        let completed = unsafe { (utils.is_completed_fn)(utils.ptr, handle, &mut failed) != 0 };
        if !completed {
            return ApiCallStatus::Pending;
        }
        if failed != 0 {
            return ApiCallStatus::Failed(0);
        }
        let expected_cb = match kind {
            ApiCallKind::Subscribe => CB_SUBSCRIBE_RESULT,
            ApiCallKind::Unsubscribe => CB_UNSUBSCRIBE_RESULT,
        };
        let mut res = PublishedFileSubResult::default();
        let mut res_failed: u8 = 0;
        let got = unsafe {
            (utils.get_result_fn)(
                utils.ptr,
                handle,
                (&mut res as *mut PublishedFileSubResult).cast::<c_void>(),
                std::mem::size_of::<PublishedFileSubResult>() as c_int,
                expected_cb,
                &mut res_failed,
            ) != 0
        };
        if !got {
            // Do not silently claim Ok if Steam rejected the buffer size or callback ID;
            // fall back to state polling so a layout mismatch never masquerades as success.
            return ApiCallStatus::Unavailable;
        }
        if res_failed != 0 {
            return ApiCallStatus::Failed(0);
        }
        let code = res.result;
        if code == ERESULT_OK {
            ApiCallStatus::Ok
        } else {
            ApiCallStatus::Failed(code)
        }
    }

    pub(super) fn trigger_download(&self, workshop_id: u64) -> bool {
        unsafe { (self.download_fn)(self.ugc_ptr, workshop_id, 1) != 0 }
    }

    pub(super) fn item_state(&self, workshop_id: u64) -> u32 {
        unsafe { (self.get_state_fn)(self.ugc_ptr, workshop_id) }
    }

    pub(super) fn download_info(&self, workshop_id: u64) -> Option<(u64, u64)> {
        let mut downloaded = 0u64;
        let mut total = 0u64;
        let ok = unsafe {
            (self.get_download_info_fn)(
                self.ugc_ptr,
                workshop_id,
                &mut downloaded as *mut u64,
                &mut total as *mut u64,
            ) != 0
        };
        if ok && total > 0 {
            Some((downloaded, total))
        } else {
            None
        }
    }
}

impl Drop for SteamworksHost {
    fn drop(&mut self) {
        self.pump_callbacks(Duration::from_millis(250));
        unsafe {
            (self.shutdown_fn)();
        }
    }
}

fn resolve_optional_utils_syms(
    lib: &'static Library,
    utils_symbol: Option<&str>,
) -> Option<(SteamUtilsAccessorFn, IsApiCallCompletedFn, GetApiCallResultFn)> {
    let is_completed: IsApiCallCompletedFn = unsafe {
        *lib.get::<IsApiCallCompletedFn>(b"SteamAPI_ISteamUtils_IsAPICallCompleted\0")
            .ok()?
    };
    let get_result: GetApiCallResultFn = unsafe {
        *lib.get::<GetApiCallResultFn>(b"SteamAPI_ISteamUtils_GetAPICallResult\0")
            .ok()?
    };
    let mut acc: Option<SteamUtilsAccessorFn> = None;
    if let Some(sym) = utils_symbol
        && let Ok(c) = CString::new(sym)
        && let Ok(f) = unsafe { lib.get::<SteamUtilsAccessorFn>(c.as_bytes_with_nul()) }
    {
        acc = Some(*f);
    }
    if acc.is_none() {
        for ver in (7..=20).rev() {
            if let Ok(c) = CString::new(format!("SteamAPI_SteamUtils_v{ver:03}"))
                && let Ok(f) = unsafe { lib.get::<SteamUtilsAccessorFn>(c.as_bytes_with_nul()) }
            {
                acc = Some(*f);
                break;
            }
        }
    }
    Some((acc?, is_completed, get_result))
}

fn resolve_ugc_accessor(lib: &'static Library, ugc_symbol: &str) -> Result<SteamUgcAccessorFn> {
    let primary = CString::new(ugc_symbol)?;
    if let Ok(acc) = unsafe { lib.get::<SteamUgcAccessorFn>(primary.as_bytes_with_nul()) } {
        return Ok(*acc);
    }
    for ver in (10..=40).rev() {
        let cand = CString::new(format!("SteamAPI_SteamUGC_v{ver:03}"))?;
        if let Ok(acc) = unsafe { lib.get::<SteamUgcAccessorFn>(cand.as_bytes_with_nul()) } {
            return Ok(*acc);
        }
    }
    Err(anyhow!("could not locate ISteamUGC accessor ({ugc_symbol})"))
}

