use crate::app_meta::RIMWORLD_APP_ID;
use crate::local_mods::find_about_xml;
use crate::process_guard::{hidden_command, own_exe};
use anyhow::{Context, Result, anyhow, bail};
use libloading::{Library, Symbol};
use std::collections::HashMap;
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

// Steam EItemState bitflags
pub const ITEM_STATE_SUBSCRIBED: u32 = 1;
pub const ITEM_STATE_INSTALLED: u32 = 4;
pub const ITEM_STATE_NEEDS_UPDATE: u32 = 8;
pub const ITEM_STATE_DOWNLOADING: u32 = 16;
pub const ITEM_STATE_DOWNLOAD_PENDING: u32 = 32;

/// Serializes Steamworks Init/Shutdown so two sessions can never overlap in one process.
static STEAM_SESSION_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Loaded `libsteam_api.so` handles kept resident for the life of the process.
/// Avoiding `dlclose` prevents segfaults if Steamworks IPC threads linger after
/// `SteamAPI_Shutdown` or when a second Apply/Rollback opens a new session.
static LOADED_LIBS: LazyLock<Mutex<HashMap<PathBuf, &'static Library>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Sets `SteamAppId` / `SteamGameId` once during single-threaded process startup
/// (before `tracing` or GPUI spawns any threads), avoiding POSIX `setenv`/`getenv`
/// data races when `SteamUgcSession::open` runs later on a worker thread.
pub fn init_steam_app_id_env() {
    let id = RIMWORLD_APP_ID.to_string();
    // SAFETY: Called only at the very start of `main()` before any other thread exists.
    unsafe {
        std::env::set_var("SteamAppId", &id);
        std::env::set_var("SteamGameId", &id);
    }
}

type InitFlatFn = unsafe extern "C" fn(*mut c_char) -> c_int;
type SteamUgcAccessorFn = unsafe extern "C" fn() -> *mut c_void;
type SteamUtilsAccessorFn = unsafe extern "C" fn() -> *mut c_void;
type SubscribeFn = unsafe extern "C" fn(*mut c_void, u64) -> u64;
type UnsubscribeFn = unsafe extern "C" fn(*mut c_void, u64) -> u64;
// Use `u8` for C `bool` returns so any non-0/1 byte from FFI can never cause Rust UB.
type DownloadItemFn = unsafe extern "C" fn(*mut c_void, u64, u8) -> u8;
type GetItemStateFn = unsafe extern "C" fn(*mut c_void, u64) -> u32;
type GetItemDownloadInfoFn = unsafe extern "C" fn(*mut c_void, u64, *mut u64, *mut u64) -> u8;
type IsApiCallCompletedFn = unsafe extern "C" fn(*mut c_void, u64, *mut u8) -> u8;
type GetApiCallResultFn =
    unsafe extern "C" fn(*mut c_void, u64, *mut c_void, c_int, c_int, *mut u8) -> u8;
type RunCallbacksFn = unsafe extern "C" fn();
type ShutdownFn = unsafe extern "C" fn();

// Steamworks callback IDs (`k_iClientRemoteStorageCallbacks = 1300`).
const CB_SUBSCRIBE_RESULT: c_int = 1313;
const CB_UNSUBSCRIBE_RESULT: c_int = 1315;
const ERESULT_OK: i32 = 1;

/// `RemoteStorageSubscribePublishedFileResult_t` /
/// `RemoteStorageUnsubscribePublishedFileResult_t` share the same layout.
/// Valve packs callbacks to 4 bytes on Linux/macOS and 8 bytes on Windows.
#[cfg(not(windows))]
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct PublishedFileSubResult {
    result: i32,
    published_file_id: u64,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PublishedFileSubResult {
    result: i32,
    published_file_id: u64,
}

/// Discovers the exported `SteamAPI_SteamUGC_vNNN` symbol from `libsteam_api.so`
/// by parsing the ELF64 `.dynsym` + `.dynstr` sections directly (no external `nm`).
pub fn discover_steam_ugc_symbol(so_path: &Path) -> Result<String> {
    let bytes = fs::read(so_path)
        .with_context(|| format!("failed reading {}", so_path.display()))?;
    if let Some(sym) = parse_elf64_dynsym_for_prefix(&bytes, "SteamAPI_SteamUGC_v") {
        return Ok(sym);
    }
    bail!(
        "could not locate SteamAPI_SteamUGC_v* symbol in {}",
        so_path.display()
    )
}

fn discover_steam_utils_symbol(so_path: &Path) -> Option<String> {
    let bytes = fs::read(so_path).ok()?;
    parse_elf64_dynsym_for_prefix(&bytes, "SteamAPI_SteamUtils_v")
}

#[cfg(test)]
fn parse_elf64_dynsym_for_ugc(data: &[u8]) -> Option<String> {
    parse_elf64_dynsym_for_prefix(data, "SteamAPI_SteamUGC_v")
}

fn parse_elf64_dynsym_for_prefix(data: &[u8], prefix: &str) -> Option<String> {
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
            let off = sym_idx.checked_mul(sh_entsize)?.checked_add(sh_offset)?;
            let end = off.checked_add(sh_entsize)?;
            let sym = data.get(off..end)?;
            let st_name = u32::from_le_bytes(sym[0..4].try_into().ok()?) as usize;
            if st_name >= strtab.len() {
                continue;
            }
            let rest = &strtab[st_name..];
            let nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
            if let Ok(name) = std::str::from_utf8(&rest[..nul])
                && name.starts_with(prefix)
            {
                if best.as_deref().map_or(true, |prev| name > prev) {
                    best = Some(name.to_string());
                }
            }
        }
    }

    best
}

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
    shutdown_fn: ShutdownFn,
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
struct SteamworksHost {
    ugc_ptr: *mut c_void,
    utils: Option<SteamUtilsFfi>,
    subscribe_fn: SubscribeFn,
    unsubscribe_fn: UnsubscribeFn,
    download_fn: DownloadItemFn,
    get_state_fn: GetItemStateFn,
    get_download_info_fn: GetItemDownloadInfoFn,
    run_callbacks_fn: RunCallbacksFn,
    shutdown_fn: ShutdownFn,
}

impl SteamworksHost {
    fn open(so_path: &Path) -> Result<Self> {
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

        // Optional ISteamUtils symbols for tracking async `SteamAPICall_t` completions.
        let utils_syms: Option<(SteamUtilsAccessorFn, IsApiCallCompletedFn, GetApiCallResultFn)> =
            (|| {
                let is_completed: IsApiCallCompletedFn = unsafe {
                    *lib.get::<IsApiCallCompletedFn>(b"SteamAPI_ISteamUtils_IsAPICallCompleted\0")
                        .ok()?
                };
                let get_result: GetApiCallResultFn = unsafe {
                    *lib.get::<GetApiCallResultFn>(b"SteamAPI_ISteamUtils_GetAPICallResult\0")
                        .ok()?
                };
                let mut acc: Option<SteamUtilsAccessorFn> = None;
                if let Some(sym) = &utils_symbol
                    && let Ok(c) = CString::new(sym.as_str())
                    && let Ok(f) = unsafe { lib.get::<SteamUtilsAccessorFn>(c.as_bytes_with_nul()) }
                {
                    acc = Some(*f);
                }
                if acc.is_none() {
                    for ver in (7..=20).rev() {
                        if let Ok(c) = CString::new(format!("SteamAPI_SteamUtils_v{ver:03}"))
                            && let Ok(f) =
                                unsafe { lib.get::<SteamUtilsAccessorFn>(c.as_bytes_with_nul()) }
                        {
                            acc = Some(*f);
                            break;
                        }
                    }
                }
                Some((acc?, is_completed, get_result))
            })();

        let mut ugc_accessor: Option<SteamUgcAccessorFn> = None;
        let primary = CString::new(ugc_symbol.as_str())?;
        if let Ok(acc) = unsafe { lib.get::<SteamUgcAccessorFn>(primary.as_bytes_with_nul()) } {
            ugc_accessor = Some(*acc);
        } else {
            for ver in (10..=40).rev() {
                let cand = CString::new(format!("SteamAPI_SteamUGC_v{ver:03}"))?;
                if let Ok(acc) = unsafe { lib.get::<SteamUgcAccessorFn>(cand.as_bytes_with_nul()) }
                {
                    ugc_accessor = Some(*acc);
                    break;
                }
            }
        }
        let ugc_accessor = ugc_accessor
            .ok_or_else(|| anyhow!("could not locate ISteamUGC accessor ({ugc_symbol})"))?;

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

    fn pump_callbacks(&self, total: Duration) {
        let end = Instant::now() + total;
        while Instant::now() < end {
            unsafe { (self.run_callbacks_fn)() };
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn tick_callbacks(&self) {
        unsafe { (self.run_callbacks_fn)() };
    }

    fn subscribe_async(&self, workshop_id: u64) -> u64 {
        unsafe { (self.subscribe_fn)(self.ugc_ptr, workshop_id) }
    }

    fn unsubscribe_async(&self, workshop_id: u64) -> u64 {
        unsafe { (self.unsubscribe_fn)(self.ugc_ptr, workshop_id) }
    }

    fn poll_api_call(&self, handle: u64, kind: ApiCallKind) -> ApiCallStatus {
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

    fn trigger_download(&self, workshop_id: u64) -> bool {
        unsafe { (self.download_fn)(self.ugc_ptr, workshop_id, 1) != 0 }
    }

    fn item_state(&self, workshop_id: u64) -> u32 {
        unsafe { (self.get_state_fn)(self.ugc_ptr, workshop_id) }
    }

    fn download_info(&self, workshop_id: u64) -> Option<(u64, u64)> {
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

/// Argument that turns the app binary into the Steamworks helper (`run_host`).
pub const HOST_FLAG: &str = "--steamworks-host";

/// Marks protocol lines on the helper's stdout. `libsteam_api` prints its own
/// chatter there too, possibly mid-line, so replies are found by this marker.
const REPLY_MARKER: &str = "@pu ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApiCallKind {
    Subscribe,
    Unsubscribe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApiCallStatus {
    Pending,
    Ok,
    Failed(i32),
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ItemPoll {
    state: u32,
    download: Option<(u64, u64)>,
}

/// The calls the app makes on a Steamworks session, as served by the helper.
trait UgcBackend {
    fn tick(&self);
    fn subscribe(&self, workshop_id: u64) -> u64;
    fn unsubscribe(&self, workshop_id: u64) -> u64;
    fn poll_api_call(&self, handle: u64, kind: ApiCallKind) -> ApiCallStatus;
    fn download(&self, workshop_id: u64) -> bool;
    fn state(&self, workshop_id: u64) -> u32;
    fn info(&self, workshop_id: u64) -> Option<(u64, u64)>;
}

impl UgcBackend for SteamworksHost {
    fn tick(&self) {
        self.tick_callbacks();
    }
    fn subscribe(&self, workshop_id: u64) -> u64 {
        self.subscribe_async(workshop_id)
    }
    fn unsubscribe(&self, workshop_id: u64) -> u64 {
        self.unsubscribe_async(workshop_id)
    }
    fn poll_api_call(&self, handle: u64, kind: ApiCallKind) -> ApiCallStatus {
        SteamworksHost::poll_api_call(self, handle, kind)
    }
    fn download(&self, workshop_id: u64) -> bool {
        self.trigger_download(workshop_id)
    }
    fn state(&self, workshop_id: u64) -> u32 {
        self.item_state(workshop_id)
    }
    fn info(&self, workshop_id: u64) -> Option<(u64, u64)> {
        self.download_info(workshop_id)
    }
}

fn parse_u64_list<'a>(
    cmd: &str,
    parts: impl Iterator<Item = &'a str>,
) -> std::result::Result<Vec<u64>, String> {
    parts
        .map(|s| {
            s.parse::<u64>()
                .map_err(|_| format!("`{cmd}` needs numeric workshop IDs"))
        })
        .collect()
}

/// Answers one batched request line; `Err` carries the message for an `err` reply.
fn handle_request(backend: &impl UgcBackend, line: &str) -> std::result::Result<String, String> {
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or_default();
    match cmd {
        "subb" => {
            let ids = parse_u64_list(cmd, parts)?;
            let handles: Vec<String> = ids
                .into_iter()
                .map(|id| backend.subscribe(id).to_string())
                .collect();
            backend.tick();
            Ok(handles.join(" "))
        }
        "unsubb" => {
            let ids = parse_u64_list(cmd, parts)?;
            let handles: Vec<String> = ids
                .into_iter()
                .map(|id| backend.unsubscribe(id).to_string())
                .collect();
            backend.tick();
            Ok(handles.join(" "))
        }
        "dlb" => {
            let ids = parse_u64_list(cmd, parts)?;
            let mut flags = String::with_capacity(ids.len());
            for id in ids {
                flags.push(if backend.download(id) { '1' } else { '0' });
            }
            backend.tick();
            Ok(flags)
        }
        "poll" => {
            let ids = parse_u64_list(cmd, parts)?;
            backend.tick();
            let tokens: Vec<String> = ids
                .into_iter()
                .map(|id| {
                    let st = backend.state(id);
                    match backend.info(id) {
                        Some((got, tot)) => format!("{st}:{got}/{tot}"),
                        None => format!("{st}:-"),
                    }
                })
                .collect();
            Ok(tokens.join(" "))
        }
        "calls" => {
            let mut specs = Vec::new();
            for tok in parts {
                let (h_str, kind_str) = tok
                    .split_once(':')
                    .ok_or_else(|| format!("`calls` invalid token `{tok}`"))?;
                let handle = h_str
                    .parse::<u64>()
                    .map_err(|_| format!("`calls` invalid handle `{h_str}`"))?;
                let kind = match kind_str {
                    "s" => ApiCallKind::Subscribe,
                    "u" => ApiCallKind::Unsubscribe,
                    _ => return Err(format!("`calls` invalid kind `{kind_str}`")),
                };
                specs.push((handle, kind));
            }
            backend.tick();
            let tokens: Vec<String> = specs
                .into_iter()
                .map(|(h, k)| match backend.poll_api_call(h, k) {
                    ApiCallStatus::Pending => "p".into(),
                    ApiCallStatus::Ok => "o".into(),
                    ApiCallStatus::Failed(code) => format!("f{code}"),
                    ApiCallStatus::Unavailable => "n".into(),
                })
                .collect();
            Ok(tokens.join(" "))
        }
        other => Err(format!("unknown request `{other}`")),
    }
}

fn write_reply(out: &mut impl Write, reply: std::result::Result<String, String>) -> io::Result<()> {
    // One write per reply keeps it atomic on the pipe next to libsteam_api's output.
    let line = match reply {
        Ok(payload) => format!("{REPLY_MARKER}ok {payload}\n"),
        Err(msg) => format!("{REPLY_MARKER}err {}\n", msg.replace('\n', " ")),
    };
    out.write_all(line.as_bytes())?;
    out.flush()
}

/// Serves requests until stdin closes (the app dropped its session).
fn serve(backend: &impl UgcBackend, input: impl BufRead, mut out: impl Write) -> io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        write_reply(&mut out, handle_request(backend, &line))?;
    }
    Ok(())
}

/// Entry point of the helper child process: opens Steamworks, serves the app's
/// requests over stdin/stdout, then shuts down and exits so Steam stops counting
/// RimWorld as running. Returns the process exit code.
pub fn run_host(so_path: &Path) -> i32 {
    let mut out = io::stdout();
    let host = match SteamworksHost::open(so_path) {
        Ok(host) => host,
        Err(e) => {
            let _ = write_reply(&mut out, Err(format!("{e:#}")));
            return 1;
        }
    };
    if write_reply(&mut out, Ok("ready".into())).is_err() {
        return 1;
    }
    let served = serve(&host, io::stdin().lock(), &mut out);
    drop(host);
    i32::from(served.is_err())
}

/// Parses one stdout line of the helper; `None` for lines that are not replies.
fn parse_reply(line: &str) -> Option<std::result::Result<String, String>> {
    let reply = &line[line.find(REPLY_MARKER)? + REPLY_MARKER.len()..];
    let reply = reply.trim_end();
    if let Some(payload) = reply.strip_prefix("ok") {
        Some(Ok(payload.trim_start().to_string()))
    } else {
        Some(Err(reply.strip_prefix("err").unwrap_or(reply).trim().to_string()))
    }
}

struct HostLink {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    broken: bool,
}

impl HostLink {
    fn read_reply(&mut self) -> Result<String> {
        let mut line = String::new();
        loop {
            line.clear();
            if self.stdout.read_line(&mut line)? == 0 {
                bail!("the Steamworks helper exited");
            }
            match parse_reply(&line) {
                Some(Ok(payload)) => return Ok(payload),
                Some(Err(msg)) => bail!("{msg}"),
                None => tracing::debug!("steamworks helper: {}", line.trim_end()),
            }
        }
    }

    fn request(&mut self, cmd: &str) -> Result<String> {
        let stdin = self.stdin.as_mut().context("Steamworks helper is closed")?;
        stdin.write_all(format!("{cmd}\n").as_bytes())?;
        stdin.flush()?;
        self.read_reply()
    }

    /// Closes stdin so the helper shuts Steamworks down, then reaps it.
    fn finish(&mut self) {
        self.stdin = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                _ => break,
            }
        }
        tracing::warn!("Steamworks helper did not exit; killing it");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A Steamworks UGC session hosted by a helper child process (this same binary
/// run with `HOST_FLAG`). Dropping it ends the helper, which is what tells Steam
/// that "RimWorld" stopped, so the game can be launched again right after.
pub struct SteamUgcSession {
    _session_guard: MutexGuard<'static, ()>,
    link: RefCell<HostLink>,
}

impl SteamUgcSession {
    pub fn open(so_path: &Path) -> Result<Self> {
        if !so_path.is_file() {
            bail!("Steamworks library not found at {}", so_path.display());
        }
        let session_guard = STEAM_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = hidden_command(own_exe()?)
            .arg(HOST_FLAG)
            .arg(so_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("failed starting the Steamworks helper process")?;
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().context("helper has no stdout")?);
        let mut link = HostLink {
            child,
            stdin,
            stdout,
            broken: false,
        };
        if let Err(e) = link.read_reply() {
            link.finish();
            return Err(e);
        }
        Ok(Self {
            _session_guard: session_guard,
            link: RefCell::new(link),
        })
    }
}

/// Max concurrent `SubscribeItem` / `UnsubscribeItem` RPCs in flight at once.
/// Keeps Steam's local IPC and Workshop backend responsive without blocking
/// one item at a time.
const MAX_IN_FLIGHT_RPC: usize = 12;
/// Max IDs packed into one stdin command line (well under Linux's 4096-byte PIPE_BUF).
const HELPER_BATCH_CHUNK: usize = 64;
/// Fallback dispatch chunk + pacing if `ISteamUtils` is unavailable.
const FALLBACK_DISPATCH_CHUNK: usize = 4;
const FALLBACK_DISPATCH_PACING: Duration = Duration::from_millis(250);
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(100);
const CONFIRMED_UNSUB_SETTLE: Duration = Duration::from_millis(300);
const FALLBACK_UNSUB_SETTLE: Duration = Duration::from_millis(1500);
const INSTALL_RETRIGGER_INTERVAL: Duration = Duration::from_secs(4);

/// Event delivered by [`SteamUgcSession::sync_batch`] as items finish.
pub enum SyncBatchEvent {
    RemovalDone(u64, Result<()>),
    InstallDone(u64, Result<()>),
    UpdateDone(u64, Result<bool>),
    /// Fired once at the end of a poll tick in which at least one item finished,
    /// so callers can commit `ModsConfig.xml` / `history.json` once per tick.
    TickFlush,
}

trait UgcOps {
    fn is_broken(&self) -> bool;
    fn subscribe_many(&self, wids: &[u64]) -> Vec<u64>;
    fn unsubscribe_many(&self, wids: &[u64]) -> Vec<u64>;
    fn poll_calls(&self, calls: &[(u64, ApiCallKind)]) -> Vec<ApiCallStatus>;
    fn trigger_downloads(&self, wids: &[u64]);
    fn poll_items(&self, wids: &[u64]) -> Vec<ItemPoll>;
}

fn parse_poll_token(tok: &str) -> ItemPoll {
    let Some((st_str, dl_str)) = tok.split_once(':') else {
        return ItemPoll::default();
    };
    let state = st_str.parse::<u32>().unwrap_or(0);
    let download = if dl_str == "-" {
        None
    } else {
        dl_str
            .split_once('/')
            .and_then(|(g, t)| Some((g.parse::<u64>().ok()?, t.parse::<u64>().ok()?)))
    };
    ItemPoll { state, download }
}

fn parse_call_status_token(tok: &str) -> ApiCallStatus {
    match tok {
        "p" => ApiCallStatus::Pending,
        "o" => ApiCallStatus::Ok,
        "n" => ApiCallStatus::Unavailable,
        s => s
            .strip_prefix('f')
            .and_then(|code| code.parse::<i32>().ok())
            .map_or(ApiCallStatus::Unavailable, ApiCallStatus::Failed),
    }
}

/// Inputs and per-operation timeouts for [`SteamUgcSession::sync_batch`].
pub struct SyncBatchSpec<'a> {
    pub removals: &'a [(u64, String)],
    pub installs: &'a [(u64, String)],
    pub updates: &'a [(u64, String)],
    pub workshop_content_dir: Option<&'a Path>,
    pub uninstall_timeout: Duration,
    pub install_timeout: Duration,
    pub update_timeout: Duration,
}

impl SteamUgcSession {
    /// Sends one request; a dead helper marks the session broken so active
    /// batches fail remaining items immediately instead of stalling.
    fn call(&self, cmd: &str) -> Option<String> {
        let mut link = self.link.borrow_mut();
        if link.broken {
            return None;
        }
        match link.request(cmd) {
            Ok(payload) => Some(payload),
            Err(e) => {
                tracing::warn!("Steamworks helper request `{cmd}` failed: {e:#}");
                link.broken = true;
                None
            }
        }
    }

    fn call_chunked<T, R: Clone>(
        &self,
        cmd: &str,
        items: &[T],
        fmt_item: impl Fn(&T, &mut String),
        parse_tok: impl Fn(&str) -> R,
        fallback: R,
    ) -> Vec<R> {
        let mut out = Vec::with_capacity(items.len());
        for chunk in items.chunks(HELPER_BATCH_CHUNK) {
            let mut line = String::from(cmd);
            for item in chunk {
                line.push(' ');
                fmt_item(item, &mut line);
            }
            if let Some(payload) = self.call(&line) {
                let mut parsed = payload.split_whitespace().map(&parse_tok);
                for _ in chunk {
                    out.push(parsed.next().unwrap_or_else(|| fallback.clone()));
                }
            } else {
                out.extend(std::iter::repeat_n(fallback.clone(), chunk.len()));
            }
        }
        out
    }

    /// Runs removals, installations, and updates concurrently inside one Steamworks
    /// loop using a sliding window of async `SubscribeItem`/`UnsubscribeItem` RPCs
    /// and batched helper polling.
    pub fn sync_batch<P, C>(&self, spec: &SyncBatchSpec<'_>, on_progress: P, on_event: C)
    where
        P: FnMut(f32, String),
        C: FnMut(SyncBatchEvent),
    {
        sync_batch_with_ops(self, spec, DEFAULT_POLL_INTERVAL, on_progress, on_event);
    }

    /// Has Steam download the newest version of already installed items in one
    /// batched queue and poll loop.
    pub fn update_batch<P, C>(
        &self,
        items: &[(u64, String)],
        per_item_timeout: Duration,
        on_progress: P,
        mut on_item_done: C,
    ) where
        P: FnMut(f32, String),
        C: FnMut(u64, Result<bool>),
    {
        let spec = SyncBatchSpec {
            removals: &[],
            installs: &[],
            updates: items,
            workshop_content_dir: None,
            uninstall_timeout: per_item_timeout,
            install_timeout: per_item_timeout,
            update_timeout: per_item_timeout,
        };
        sync_batch_with_ops(self, &spec, DEFAULT_POLL_INTERVAL, on_progress, |ev| {
            if let SyncBatchEvent::UpdateDone(wid, res) = ev {
                on_item_done(wid, res);
            }
        });
    }
}

impl UgcOps for SteamUgcSession {
    fn is_broken(&self) -> bool {
        self.link.borrow().broken
    }

    fn subscribe_many(&self, wids: &[u64]) -> Vec<u64> {
        self.call_chunked("subb", wids, |w, s| s.push_str(&w.to_string()), |t| t.parse().unwrap_or(0), 0)
    }

    fn unsubscribe_many(&self, wids: &[u64]) -> Vec<u64> {
        self.call_chunked("unsubb", wids, |w, s| s.push_str(&w.to_string()), |t| t.parse().unwrap_or(0), 0)
    }

    fn poll_calls(&self, calls: &[(u64, ApiCallKind)]) -> Vec<ApiCallStatus> {
        self.call_chunked(
            "calls",
            calls,
            |&(h, k), s| {
                s.push_str(&h.to_string());
                s.push(':');
                s.push(match k {
                    ApiCallKind::Subscribe => 's',
                    ApiCallKind::Unsubscribe => 'u',
                });
            },
            parse_call_status_token,
            ApiCallStatus::Unavailable,
        )
    }

    fn trigger_downloads(&self, wids: &[u64]) {
        for chunk in wids.chunks(HELPER_BATCH_CHUNK) {
            let mut line = String::from("dlb");
            for wid in chunk {
                line.push(' ');
                line.push_str(&wid.to_string());
            }
            let _ = self.call(&line);
        }
    }

    fn poll_items(&self, wids: &[u64]) -> Vec<ItemPoll> {
        self.call_chunked(
            "poll",
            wids,
            |w, s| s.push_str(&w.to_string()),
            parse_poll_token,
            ItemPoll::default(),
        )
    }
}

/// Steam `EResult` codes that are transient (IPC failure, generic fail, timeout,
/// busy, rate limit, service unavailable) and worth retrying with backoff.
fn is_retryable_eresult(code: i32) -> bool {
    matches!(code, 0 | 2 | 16 | 20 | 25 | 35)
}

fn retry_backoff(attempts: u8) -> Duration {
    match attempts {
        0 | 1 => Duration::from_millis(1200),
        _ => Duration::from_millis(2500),
    }
}

enum RpcResolution {
    StillPending,
    Confirmed,
    Unavailable,
    RetryAfter(Duration),
    PermanentFail(i32),
    TimedOut,
}

fn resolve_rpc_status(
    status: ApiCallStatus,
    sent_at: Instant,
    attempts: u8,
    now: Instant,
) -> RpcResolution {
    match status {
        ApiCallStatus::Ok => RpcResolution::Confirmed,
        ApiCallStatus::Unavailable => RpcResolution::Unavailable,
        ApiCallStatus::Failed(code) if is_retryable_eresult(code) && attempts < 3 => {
            RpcResolution::RetryAfter(retry_backoff(attempts))
        }
        ApiCallStatus::Failed(code) => RpcResolution::PermanentFail(code),
        ApiCallStatus::Pending if now.duration_since(sent_at) > RPC_TIMEOUT => {
            RpcResolution::TimedOut
        }
        ApiCallStatus::Pending => RpcResolution::StillPending,
    }
}

enum RemovalPhase {
    Queued { ready_at: Instant, attempts: u8 },
    Unsubscribing { handle: u64, sent_at: Instant, attempts: u8 },
    Settling {
        started_at: Instant,
        unsubscribed_since: Option<Instant>,
        rpc_confirmed: bool,
        fail_if_subscribed: Option<i32>,
    },
}

struct PendingRemoval {
    workshop_id: u64,
    title: String,
    dispatched_at: Option<Instant>,
    retried_in_settle: bool,
    phase: RemovalPhase,
}

enum InstallPhase {
    Queued { ready_at: Instant, attempts: u8 },
    Subscribing { handle: u64, sent_at: Instant, attempts: u8 },
    Downloading {
        queued_at: Instant,
        last_progress_at: Instant,
        last_trigger_at: Instant,
        last_bytes: u64,
        fraction: f32,
    },
}

struct PendingInstall {
    workshop_id: u64,
    title: String,
    retried_subscribe: bool,
    phase: InstallPhase,
}

struct PendingUpdate {
    workshop_id: u64,
    title: String,
    watch: UpdateWatch,
}

fn queued_suffix(len: usize) -> String {
    if len > 1 {
        format!(" (+{} queued)", len - 1)
    } else {
        String::new()
    }
}

fn dispatch_rpc_window(
    ops: &impl UgcOps,
    pending_removals: &mut [PendingRemoval],
    pending_installs: &mut [PendingInstall],
    utils_available: bool,
    next_fallback_dispatch: &mut Instant,
    now: Instant,
) {
    let in_flight = pending_removals
        .iter()
        .filter(|r| matches!(r.phase, RemovalPhase::Unsubscribing { .. }))
        .count()
        + pending_installs
            .iter()
            .filter(|i| matches!(i.phase, InstallPhase::Subscribing { .. }))
            .count();

    let can_dispatch = if utils_available {
        in_flight < MAX_IN_FLIGHT_RPC
    } else {
        now >= *next_fallback_dispatch && in_flight == 0
    };
    if !can_dispatch {
        return;
    }

    let budget = if utils_available {
        MAX_IN_FLIGHT_RPC - in_flight
    } else {
        FALLBACK_DISPATCH_CHUNK
    };
    let ready_rem: Vec<usize> = pending_removals
        .iter()
        .enumerate()
        .filter_map(|(idx, r)| match r.phase {
            RemovalPhase::Queued { ready_at, .. } if ready_at <= now => Some(idx),
            _ => None,
        })
        .collect();
    let ready_ins: Vec<usize> = pending_installs
        .iter()
        .enumerate()
        .filter_map(|(idx, i)| match i.phase {
            InstallPhase::Queued { ready_at, .. } if ready_at <= now => Some(idx),
            _ => None,
        })
        .collect();

    // Interleave removals and installs so both start on tick 0.
    let (mut rem_indices, mut ins_indices) = (Vec::new(), Vec::new());
    let (mut ri, mut ii) = (0, 0);
    while rem_indices.len() + ins_indices.len() < budget
        && (ri < ready_rem.len() || ii < ready_ins.len())
    {
        if ri < ready_rem.len() {
            rem_indices.push(ready_rem[ri]);
            ri += 1;
        }
        if rem_indices.len() + ins_indices.len() < budget && ii < ready_ins.len() {
            ins_indices.push(ready_ins[ii]);
            ii += 1;
        }
    }

    if !rem_indices.is_empty() {
        let wids: Vec<u64> = rem_indices
            .iter()
            .map(|&i| pending_removals[i].workshop_id)
            .collect();
        let handles = ops.unsubscribe_many(&wids);
        for (idx, handle) in rem_indices.into_iter().zip(handles) {
            let item = &mut pending_removals[idx];
            item.dispatched_at.get_or_insert(now);
            let prev_attempts = match item.phase {
                RemovalPhase::Queued { attempts, .. } => attempts,
                _ => 0,
            };
            // A single `handle == 0` only skips RPC tracking for that item without
            // poisoning `utils_available` for the rest of the batch.
            item.phase = if utils_available && handle != 0 {
                RemovalPhase::Unsubscribing {
                    handle,
                    sent_at: now,
                    attempts: prev_attempts + 1,
                }
            } else {
                RemovalPhase::Settling {
                    started_at: now,
                    unsubscribed_since: None,
                    rpc_confirmed: false,
                    fail_if_subscribed: None,
                }
            };
        }
        if !utils_available {
            *next_fallback_dispatch = now + FALLBACK_DISPATCH_PACING;
        }
    }

    if !ins_indices.is_empty() {
        let wids: Vec<u64> = ins_indices
            .iter()
            .map(|&i| pending_installs[i].workshop_id)
            .collect();
        let handles = ops.subscribe_many(&wids);
        let mut fallback_dl = Vec::new();
        for (idx, handle) in ins_indices.into_iter().zip(handles) {
            let item = &mut pending_installs[idx];
            let prev_attempts = match item.phase {
                InstallPhase::Queued { attempts, .. } => attempts,
                _ => 0,
            };
            if utils_available && handle != 0 {
                item.phase = InstallPhase::Subscribing {
                    handle,
                    sent_at: now,
                    attempts: prev_attempts + 1,
                };
            } else {
                fallback_dl.push(item.workshop_id);
                item.phase = InstallPhase::Downloading {
                    queued_at: now,
                    last_progress_at: now,
                    last_trigger_at: now,
                    last_bytes: 0,
                    fraction: 0.10,
                };
            }
        }
        if !fallback_dl.is_empty() {
            ops.trigger_downloads(&fallback_dl);
            if !utils_available {
                *next_fallback_dispatch = now + FALLBACK_DISPATCH_PACING;
            }
        }
    }
}

fn format_batch_label(
    done_plus: usize,
    total: usize,
    remaining: usize,
    active_downloads: usize,
    spotlight_dl: Option<(bool, String, u64, u64)>,
    pending_removals: &[PendingRemoval],
    pending_installs: &[PendingInstall],
    pending_updates: &[PendingUpdate],
) -> String {
    if let Some((is_update, title, got, tot)) = spotlight_dl {
        let verb = if is_update { "Updating" } else { "Downloading" };
        let extra = if active_downloads > 1 {
            format!(" (+{} active)", active_downloads - 1)
        } else {
            queued_suffix(remaining)
        };
        return format!(
            "{verb} {done_plus}/{total}: {title} ({:.1}/{:.1} MB){extra}",
            got as f64 / (1024.0 * 1024.0),
            tot as f64 / (1024.0 * 1024.0)
        );
    }
    let active_kinds = usize::from(!pending_removals.is_empty())
        + usize::from(!pending_installs.is_empty())
        + usize::from(!pending_updates.is_empty());
    if active_kinds > 1 {
        let mut parts = Vec::new();
        if !pending_removals.is_empty() {
            parts.push(format!("{} removing", pending_removals.len()));
        }
        if !pending_installs.is_empty() {
            parts.push(format!("{} installing", pending_installs.len()));
        }
        if !pending_updates.is_empty() {
            parts.push(format!("{} updating", pending_updates.len()));
        }
        format!("Syncing {done_plus}/{total}: {}", parts.join(", "))
    } else if let Some(first) = pending_removals.first() {
        format!(
            "Removing {done_plus}/{total}: {}{}",
            first.title,
            queued_suffix(pending_removals.len())
        )
    } else if let Some(first) = pending_installs.first() {
        format!(
            "Installing {done_plus}/{total}: {}{}",
            first.title,
            queued_suffix(pending_installs.len())
        )
    } else if let Some(first) = pending_updates.first() {
        format!(
            "Updating {done_plus}/{total}: {}{}",
            first.title,
            queued_suffix(pending_updates.len())
        )
    } else {
        format!("Completed {total}/{total}")
    }
}

/// Polls every in-flight Subscribe/Unsubscribe `SteamAPICall_t` in one batched
/// helper call, transitions completed items, triggers newly subscribed downloads,
/// and returns permanently failed install `(workshop_id, eresult)` pairs.
fn poll_in_flight_rpcs(
    ops: &impl UgcOps,
    pending_removals: &mut [PendingRemoval],
    pending_installs: &mut Vec<PendingInstall>,
    utils_available: &mut bool,
    now: Instant,
) -> Vec<(u64, i32)> {
    let mut queries: Vec<(u64, ApiCallKind)> = Vec::new();
    let mut rem_map: Vec<usize> = Vec::new();
    let mut ins_map: Vec<usize> = Vec::new();
    for (idx, r) in pending_removals.iter().enumerate() {
        if let RemovalPhase::Unsubscribing { handle, .. } = r.phase {
            queries.push((handle, ApiCallKind::Unsubscribe));
            rem_map.push(idx);
        }
    }
    for (idx, i) in pending_installs.iter().enumerate() {
        if let InstallPhase::Subscribing { handle, .. } = i.phase {
            queries.push((handle, ApiCallKind::Subscribe));
            ins_map.push(idx);
        }
    }
    if queries.is_empty() {
        return Vec::new();
    }

    let statuses = ops.poll_calls(&queries);
    let rem_count = rem_map.len();
    for (pos, &idx) in rem_map.iter().enumerate() {
        let status = statuses.get(pos).copied().unwrap_or(ApiCallStatus::Unavailable);
        let (sent_at, attempts) = match pending_removals[idx].phase {
            RemovalPhase::Unsubscribing { sent_at, attempts, .. } => (sent_at, attempts),
            _ => continue,
        };
        let settle = |rpc_confirmed, fail_if_subscribed| RemovalPhase::Settling {
            started_at: now,
            unsubscribed_since: None,
            rpc_confirmed,
            fail_if_subscribed,
        };
        match resolve_rpc_status(status, sent_at, attempts, now) {
            RpcResolution::StillPending => {}
            RpcResolution::Confirmed => pending_removals[idx].phase = settle(true, None),
            RpcResolution::Unavailable => {
                *utils_available = false;
                pending_removals[idx].phase = settle(false, None);
            }
            RpcResolution::RetryAfter(wait) => {
                pending_removals[idx].phase = RemovalPhase::Queued { ready_at: now + wait, attempts };
            }
            RpcResolution::PermanentFail(code) => {
                pending_removals[idx].retried_in_settle = true;
                pending_removals[idx].phase = settle(false, Some(code));
            }
            RpcResolution::TimedOut => pending_removals[idx].phase = settle(false, None),
        }
    }

    let mut newly_subscribed_dls: Vec<u64> = Vec::new();
    let mut failed_indices: Vec<(usize, i32)> = Vec::new();
    for (offset, &idx) in ins_map.iter().enumerate() {
        let status = statuses
            .get(rem_count + offset)
            .copied()
            .unwrap_or(ApiCallStatus::Unavailable);
        let (sent_at, attempts) = match pending_installs[idx].phase {
            InstallPhase::Subscribing { sent_at, attempts, .. } => (sent_at, attempts),
            _ => continue,
        };
        let start_dl = || InstallPhase::Downloading {
            queued_at: now,
            last_progress_at: now,
            last_trigger_at: now,
            last_bytes: 0,
            fraction: 0.12,
        };
        match resolve_rpc_status(status, sent_at, attempts, now) {
            RpcResolution::StillPending => {}
            RpcResolution::Confirmed | RpcResolution::TimedOut => {
                newly_subscribed_dls.push(pending_installs[idx].workshop_id);
                pending_installs[idx].phase = start_dl();
            }
            RpcResolution::Unavailable => {
                *utils_available = false;
                newly_subscribed_dls.push(pending_installs[idx].workshop_id);
                pending_installs[idx].phase = start_dl();
            }
            RpcResolution::RetryAfter(wait) => {
                pending_installs[idx].phase = InstallPhase::Queued { ready_at: now + wait, attempts };
            }
            RpcResolution::PermanentFail(code) => failed_indices.push((idx, code)),
        }
    }

    if !newly_subscribed_dls.is_empty() {
        ops.trigger_downloads(&newly_subscribed_dls);
    }

    failed_indices
        .into_iter()
        .rev()
        .map(|(idx, code)| (pending_installs.remove(idx).workshop_id, code))
        .collect()
}

fn sync_batch_with_ops<O, P, C>(
    ops: &O,
    spec: &SyncBatchSpec<'_>,
    poll_interval: Duration,
    on_progress: P,
    on_event: C,
) where
    O: UgcOps,
    P: FnMut(f32, String),
    C: FnMut(SyncBatchEvent),
{
    sync_batch_core(
        ops,
        spec,
        poll_interval,
        INSTALL_RETRIGGER_INTERVAL,
        on_progress,
        on_event,
    );
}

fn sync_batch_core<O, P, C>(
    ops: &O,
    spec: &SyncBatchSpec<'_>,
    poll_interval: Duration,
    retrigger_interval: Duration,
    mut on_progress: P,
    mut on_event: C,
) where
    O: UgcOps,
    P: FnMut(f32, String),
    C: FnMut(SyncBatchEvent),
{
    let total = spec.removals.len() + spec.installs.len() + spec.updates.len();
    if total == 0 {
        return;
    }

    let start = Instant::now();
    let mut pending_removals: Vec<PendingRemoval> = spec
        .removals
        .iter()
        .map(|(wid, title)| PendingRemoval {
            workshop_id: *wid,
            title: title.clone(),
            dispatched_at: None,
            retried_in_settle: false,
            phase: RemovalPhase::Queued { ready_at: start, attempts: 0 },
        })
        .collect();
    let mut pending_installs: Vec<PendingInstall> = spec
        .installs
        .iter()
        .map(|(wid, title)| PendingInstall {
            workshop_id: *wid,
            title: title.clone(),
            retried_subscribe: false,
            phase: InstallPhase::Queued { ready_at: start, attempts: 0 },
        })
        .collect();
    let mut pending_updates: Vec<PendingUpdate> = spec
        .updates
        .iter()
        .map(|(wid, title)| PendingUpdate {
            workshop_id: *wid,
            title: title.clone(),
            watch: UpdateWatch::new(start),
        })
        .collect();

    if !pending_updates.is_empty() {
        let update_wids: Vec<u64> = pending_updates.iter().map(|u| u.workshop_id).collect();
        ops.trigger_downloads(&update_wids);
    }

    let mut finished = 0usize;
    let mut utils_available = true;
    let mut next_fallback_dispatch = start;
    // Steam downloads Workshop items serially (one active job/validation at a time).
    // Track queue-wide download progress so items waiting in DOWNLOAD_PENDING do not
    // time out while another item in the batch is actively downloading or validating.
    let mut batch_dl_progress_at = start;
    let mut last_retrigger_at = start;

    while !pending_removals.is_empty() || !pending_installs.is_empty() || !pending_updates.is_empty()
    {
        if ops.is_broken() {
            let err = || anyhow!("Steamworks helper disconnected");
            for r in pending_removals.drain(..) {
                on_event(SyncBatchEvent::RemovalDone(r.workshop_id, Err(err())));
            }
            for i in pending_installs.drain(..) {
                on_event(SyncBatchEvent::InstallDone(i.workshop_id, Err(err())));
            }
            for u in pending_updates.drain(..) {
                on_event(SyncBatchEvent::UpdateDone(u.workshop_id, Err(err())));
            }
            on_event(SyncBatchEvent::TickFlush);
            return;
        }

        let now = Instant::now();

        // 1. Dispatch a concurrent window of SubscribeItem / UnsubscribeItem RPCs.
        dispatch_rpc_window(
            ops,
            &mut pending_removals,
            &mut pending_installs,
            utils_available,
            &mut next_fallback_dispatch,
            now,
        );

        // 2. Poll all in-flight RPC handles in one batched helper call.
        let mut completed_this_tick = false;
        for (wid, code) in poll_in_flight_rpcs(
            ops,
            &mut pending_removals,
            &mut pending_installs,
            &mut utils_available,
            now,
        ) {
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::InstallDone(
                wid,
                Err(anyhow!(
                    "Steam SubscribeItem failed for Workshop item {wid} (EResult={code})"
                )),
            ));
        }

        // 3. Poll all active removals, downloads, and updates in ONE batched helper call.
        let mut poll_wids: Vec<u64> = Vec::new();
        let mut poll_rem_indices: Vec<usize> = Vec::new();
        let mut poll_ins_indices: Vec<usize> = Vec::new();
        for (idx, r) in pending_removals.iter().enumerate() {
            if matches!(r.phase, RemovalPhase::Settling { .. }) {
                poll_wids.push(r.workshop_id);
                poll_rem_indices.push(idx);
            }
        }
        for (idx, i) in pending_installs.iter().enumerate() {
            if matches!(i.phase, InstallPhase::Downloading { .. }) {
                poll_wids.push(i.workshop_id);
                poll_ins_indices.push(idx);
            }
        }
        let update_poll_offset = poll_wids.len();
        for u in &pending_updates {
            poll_wids.push(u.workshop_id);
        }

        let polls = if poll_wids.is_empty() {
            Vec::new()
        } else {
            ops.poll_items(&poll_wids)
        };
        if ops.is_broken() {
            continue;
        }

        let mut retrigger_dls: Vec<u64> = Vec::new();
        let mut active_frac_sum = 0.0f32;
        let mut active_downloads = 0usize;
        let mut spotlight_dl: Option<(bool, String, u64, u64)> = None;

        // 3a. Evaluate settling removals.
        let mut rem_done: Vec<(usize, Result<()>)> = Vec::new();
        for (pos, &idx) in poll_rem_indices.iter().enumerate() {
            let poll = polls.get(pos).copied().unwrap_or_default();
            let wid = pending_removals[idx].workshop_id;
            let dispatched_at = pending_removals[idx].dispatched_at.unwrap_or(now);
            let retried = pending_removals[idx].retried_in_settle;
            let state = poll.state;
            let still_subscribed = (state & ITEM_STATE_SUBSCRIBED) != 0;

            let mut requeue = false;
            if let RemovalPhase::Settling {
                started_at,
                unsubscribed_since,
                rpc_confirmed,
                fail_if_subscribed,
            } = &mut pending_removals[idx].phase
            {
                if !still_subscribed {
                    let dir_missing = spec
                        .workshop_content_dir
                        .is_none_or(|d| !d.join(wid.to_string()).exists());
                    let settle_needed = if *rpc_confirmed {
                        CONFIRMED_UNSUB_SETTLE
                    } else {
                        FALLBACK_UNSUB_SETTLE
                    };
                    let ready = dir_missing
                        || now.duration_since(*unsubscribed_since.get_or_insert(now))
                            >= settle_needed;
                    if ready {
                        rem_done.push((idx, Ok(())));
                        continue;
                    }
                    active_frac_sum += 0.85;
                } else if let Some(code) = *fail_if_subscribed {
                    rem_done.push((
                        idx,
                        Err(anyhow!(
                            "Steam UnsubscribeItem failed for Workshop item {wid} (EResult={code}, state=0x{state:x})"
                        )),
                    ));
                    continue;
                } else {
                    *unsubscribed_since = None;
                    if !retried && now.duration_since(*started_at) > Duration::from_secs(4) {
                        requeue = true;
                    }
                    active_frac_sum += 0.50;
                }

                if now.duration_since(dispatched_at) > spec.uninstall_timeout {
                    rem_done.push((
                        idx,
                        if !still_subscribed {
                            Ok(())
                        } else {
                            Err(anyhow!(
                                "timed out waiting for Steam to unsubscribe Workshop item {wid} (state=0x{state:x})"
                            ))
                        },
                    ));
                    continue;
                }
            }
            if requeue {
                pending_removals[idx].retried_in_settle = true;
                pending_removals[idx].phase = RemovalPhase::Queued { ready_at: now, attempts: 1 };
            }
        }
        for (idx, res) in rem_done.into_iter().rev() {
            let done_item = pending_removals.remove(idx);
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::RemovalDone(done_item.workshop_id, res));
        }

        // Pre-scan download/update polls so queue-wide progress and active-download
        // state are known before checking any individual item's timeout or retrigger.
        let ins_poll_offset = poll_rem_indices.len();
        let mut any_download_active = false;
        let mut any_byte_progress = false;
        for (pos, &idx) in poll_ins_indices.iter().enumerate() {
            let poll = polls.get(ins_poll_offset + pos).copied().unwrap_or_default();
            if (poll.state & ITEM_STATE_DOWNLOADING) != 0 {
                any_download_active = true;
            }
            if let (Some((got, _)), InstallPhase::Downloading { last_bytes, .. }) =
                (poll.download, &pending_installs[idx].phase)
                && got > *last_bytes
            {
                any_byte_progress = true;
            }
        }
        for (pos, u) in pending_updates.iter().enumerate() {
            let poll = polls.get(update_poll_offset + pos).copied().unwrap_or_default();
            if (poll.state & ITEM_STATE_DOWNLOADING) != 0 {
                any_download_active = true;
            }
            if let Some((got, _)) = poll.download
                && got > u.watch.last_bytes
            {
                any_byte_progress = true;
            }
        }
        if any_byte_progress {
            batch_dl_progress_at = now;
        }

        // 3b. Evaluate downloading installs.
        let mut ins_done: Vec<(usize, Result<()>)> = Vec::new();
        let mut active_dl_timed_out = false;
        let mut retrigger_candidate: Option<(usize, Instant)> = None;
        for (pos, &idx) in poll_ins_indices.iter().enumerate() {
            let poll = polls.get(ins_poll_offset + pos).copied().unwrap_or_default();
            let wid = pending_installs[idx].workshop_id;
            let state = poll.state;
            let dl = poll.download;
            let is_actively_downloading = (state & ITEM_STATE_DOWNLOADING) != 0;
            let is_downloading =
                (state & (ITEM_STATE_DOWNLOADING | ITEM_STATE_DOWNLOAD_PENDING)) != 0;
            let is_installed = (state & ITEM_STATE_INSTALLED) != 0
                && (state & ITEM_STATE_NEEDS_UPDATE) == 0
                && !is_downloading;

            if spec
                .workshop_content_dir
                .is_some_and(|d| find_about_xml(&d.join(wid.to_string())).is_some())
                && !is_downloading
            {
                batch_dl_progress_at = now;
                ins_done.push((idx, Ok(())));
                continue;
            }

            let retried_sub = pending_installs[idx].retried_subscribe;
            let item = &mut pending_installs[idx];
            let mut resub = false;
            if let InstallPhase::Downloading {
                queued_at,
                last_progress_at,
                last_trigger_at,
                last_bytes,
                fraction,
            } = &mut item.phase
            {
                if let Some((got, tot)) = dl {
                    if got > *last_bytes {
                        *last_bytes = got;
                        *last_progress_at = now;
                        batch_dl_progress_at = now;
                    }
                    *fraction = (got as f32 / tot.max(1) as f32).clamp(0.12, 0.99);
                    active_frac_sum += *fraction;
                    active_downloads += 1;
                    if spotlight_dl.is_none() {
                        spotlight_dl = Some((false, item.title.clone(), got, tot));
                    }
                } else if is_installed {
                    *fraction = 0.95;
                    active_frac_sum += 0.95;
                } else if is_downloading {
                    *fraction = (*fraction).max(0.15);
                    active_frac_sum += *fraction;
                    active_downloads += 1;
                } else {
                    active_frac_sum += *fraction;
                }

                if !retried_sub
                    && now.duration_since(*queued_at) > Duration::from_secs(10)
                    && (state & ITEM_STATE_SUBSCRIBED) == 0
                {
                    resub = true;
                } else if !any_download_active
                    && now.duration_since(*queued_at) > retrigger_interval
                    && !is_downloading
                    && (state & ITEM_STATE_INSTALLED) == 0
                    && now.duration_since(*last_trigger_at) >= retrigger_interval
                    && now.duration_since(last_retrigger_at) >= retrigger_interval
                {
                    let pick = match retrigger_candidate {
                        Some((_, prev_at)) => *last_trigger_at < prev_at,
                        None => true,
                    };
                    if pick {
                        retrigger_candidate = Some((idx, *last_trigger_at));
                    }
                }

                // Active downloads time out on their own progress clock; queued items
                // stay anchored to queue-wide progress so they get a full timeout
                // window once they actually receive the active download slot.
                if is_actively_downloading {
                    if now.duration_since(*last_progress_at) > spec.install_timeout {
                        active_dl_timed_out = true;
                        batch_dl_progress_at = now;
                        ins_done.push((
                            idx,
                            Err(anyhow!(
                                "timed out waiting for Steam to download Workshop item {wid} (state=0x{state:x})"
                            )),
                        ));
                        continue;
                    }
                } else {
                    *last_progress_at = (*last_progress_at).max(batch_dl_progress_at);
                    if !any_download_active
                        && !active_dl_timed_out
                        && now.duration_since(*last_progress_at) > spec.install_timeout
                    {
                        ins_done.push((
                            idx,
                            Err(anyhow!(
                                "timed out waiting for Steam to download Workshop item {wid} (state=0x{state:x})"
                            )),
                        ));
                        continue;
                    }
                }
            }
            if resub {
                pending_installs[idx].retried_subscribe = true;
                pending_installs[idx].phase = InstallPhase::Queued { ready_at: now, attempts: 1 };
            }
        }
        if active_dl_timed_out {
            // Give queued siblings a fresh timeout window now that the stuck front
            // item is being dropped.
            for item in &mut pending_installs {
                if let InstallPhase::Downloading { last_progress_at, .. } = &mut item.phase {
                    *last_progress_at = (*last_progress_at).max(batch_dl_progress_at);
                }
            }
            for u in &mut pending_updates {
                u.watch.last_progress_at = u.watch.last_progress_at.max(batch_dl_progress_at);
            }
        }
        if let Some((idx, _)) = retrigger_candidate
            && !ins_done.iter().any(|(done_idx, _)| *done_idx == idx)
        {
            if let InstallPhase::Downloading { last_trigger_at, .. } =
                &mut pending_installs[idx].phase
            {
                *last_trigger_at = now;
            }
            last_retrigger_at = now;
            retrigger_dls.push(pending_installs[idx].workshop_id);
        }
        for (idx, res) in ins_done.into_iter().rev() {
            let done_item = pending_installs.remove(idx);
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::InstallDone(done_item.workshop_id, res));
        }

        // 3c. Evaluate updates.
        let mut upd_done: Vec<(usize, Result<bool>)> = Vec::new();
        let mut update_active_timed_out = false;
        for (pos, u) in pending_updates.iter_mut().enumerate() {
            let poll = polls.get(update_poll_offset + pos).copied().unwrap_or_default();
            let is_actively_downloading = (poll.state & ITEM_STATE_DOWNLOADING) != 0;
            match u.watch.observe_in_queue(
                poll.state,
                poll.download,
                now,
                spec.update_timeout,
                batch_dl_progress_at,
                any_download_active || active_dl_timed_out || update_active_timed_out,
            ) {
                UpdateVerdict::Waiting { retrigger } => {
                    if retrigger
                        && !any_download_active
                        && retrigger_dls.is_empty()
                        && now.duration_since(last_retrigger_at) >= retrigger_interval
                    {
                        last_retrigger_at = now;
                        retrigger_dls.push(u.workshop_id);
                    }
                    active_frac_sum += u.watch.fraction;
                    if let Some((got, tot)) = poll.download {
                        active_downloads += 1;
                        if spotlight_dl.is_none() {
                            spotlight_dl = Some((true, u.title.clone(), got, tot));
                        }
                    }
                }
                UpdateVerdict::Done(downloaded) => {
                    if downloaded {
                        batch_dl_progress_at = now;
                    }
                    upd_done.push((pos, Ok(downloaded)));
                }
                UpdateVerdict::Stalled => {
                    if is_actively_downloading {
                        update_active_timed_out = true;
                        batch_dl_progress_at = now;
                    }
                    upd_done.push((
                        pos,
                        Err(anyhow!(
                            "Steam did not download Workshop item {} (state=0x{:x})",
                            u.workshop_id,
                            poll.state
                        )),
                    ));
                }
            }
        }
        if update_active_timed_out {
            for item in &mut pending_installs {
                if let InstallPhase::Downloading { last_progress_at, .. } = &mut item.phase {
                    *last_progress_at = (*last_progress_at).max(batch_dl_progress_at);
                }
            }
            for u in &mut pending_updates {
                u.watch.last_progress_at = u.watch.last_progress_at.max(batch_dl_progress_at);
            }
        }
        for (idx, res) in upd_done.into_iter().rev() {
            let done_item = pending_updates.remove(idx);
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::UpdateDone(done_item.workshop_id, res));
        }

        if !retrigger_dls.is_empty() {
            ops.trigger_downloads(&retrigger_dls);
        }
        if completed_this_tick {
            on_event(SyncBatchEvent::TickFlush);
        }

        active_frac_sum += pending_removals
            .iter()
            .filter(|r| matches!(r.phase, RemovalPhase::Unsubscribing { .. }))
            .count() as f32
            * 0.25
            + pending_installs
                .iter()
                .filter(|i| matches!(i.phase, InstallPhase::Subscribing { .. }))
                .count() as f32
                * 0.08;

        let remaining = pending_removals.len() + pending_installs.len() + pending_updates.len();
        let overall = ((finished as f32 + active_frac_sum) / total as f32).clamp(0.0, 1.0);
        let label = format_batch_label(
            (finished + 1).min(total),
            total,
            remaining,
            active_downloads,
            spotlight_dl,
            &pending_removals,
            &pending_installs,
            &pending_updates,
        );
        on_progress(overall, label);

        if remaining > 0 && !poll_interval.is_zero() {
            thread::sleep(poll_interval);
        }
    }
}

/// What one polled item update has come to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateVerdict {
    Waiting { retrigger: bool },
    /// `true` when Steam was seen downloading it.
    Done(bool),
    Stalled,
}

/// Follows one `DownloadItem` request through Steam's item state flags. Right
/// after the request Steam may still report the old copy as installed and
/// clean, so "done" needs either a download seen and then settled, or a quiet
/// grace period in which Steam never started one.
#[derive(Debug, Clone)]
struct UpdateWatch {
    started_at: Instant,
    last_progress_at: Instant,
    last_bytes: u64,
    saw_busy: bool,
    clean_since: Option<Instant>,
    retriggered: bool,
    fraction: f32,
}

const UPDATE_SETTLE: Duration = Duration::from_secs(1);
const UPDATE_QUIET_GRACE: Duration = Duration::from_secs(8);
const UPDATE_RETRIGGER_AFTER: Duration = Duration::from_secs(4);

impl UpdateWatch {
    fn new(now: Instant) -> Self {
        Self {
            started_at: now,
            last_progress_at: now,
            last_bytes: 0,
            saw_busy: false,
            clean_since: None,
            retriggered: false,
            fraction: 0.0,
        }
    }

    #[cfg(test)]
    fn observe(
        &mut self,
        state: u32,
        dl: Option<(u64, u64)>,
        now: Instant,
        timeout: Duration,
    ) -> UpdateVerdict {
        self.observe_in_queue(state, dl, now, timeout, self.last_progress_at, false)
    }

    fn observe_in_queue(
        &mut self,
        state: u32,
        dl: Option<(u64, u64)>,
        now: Instant,
        timeout: Duration,
        queue_progress_at: Instant,
        any_download_active: bool,
    ) -> UpdateVerdict {
        let is_actively_downloading = (state & ITEM_STATE_DOWNLOADING) != 0;
        let busy = state & (ITEM_STATE_NEEDS_UPDATE | ITEM_STATE_DOWNLOADING | ITEM_STATE_DOWNLOAD_PENDING) != 0;
        if busy {
            self.saw_busy = true;
            self.clean_since = None;
        }
        if let Some((got, tot)) = dl {
            if got > self.last_bytes {
                self.last_bytes = got;
                self.last_progress_at = now;
            }
            self.fraction = (got as f32 / tot.max(1) as f32).clamp(0.0, 0.99);
        }
        if !busy && state & ITEM_STATE_INSTALLED != 0 {
            if self.saw_busy {
                let since = *self.clean_since.get_or_insert(now);
                if now.duration_since(since) >= UPDATE_SETTLE {
                    return UpdateVerdict::Done(true);
                }
                return UpdateVerdict::Waiting { retrigger: false };
            } else if !any_download_active {
                let since = *self.clean_since.get_or_insert(now);
                if now.duration_since(since) >= UPDATE_QUIET_GRACE {
                    return UpdateVerdict::Done(false);
                }
            } else {
                self.clean_since = None;
            }
        }
        if is_actively_downloading {
            if now.duration_since(self.last_progress_at) > timeout {
                return UpdateVerdict::Stalled;
            }
        } else {
            self.last_progress_at = self.last_progress_at.max(queue_progress_at);
            if !any_download_active && now.duration_since(self.last_progress_at) > timeout {
                return UpdateVerdict::Stalled;
            }
        }
        let retrigger = !any_download_active
            && !self.saw_busy
            && !self.retriggered
            && now.duration_since(self.started_at) >= UPDATE_RETRIGGER_AFTER;
        if retrigger {
            self.retriggered = true;
        }
        UpdateVerdict::Waiting { retrigger }
    }
}

impl Drop for SteamUgcSession {
    fn drop(&mut self) {
        self.link.get_mut().finish();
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
            let utils_sym = discover_steam_utils_symbol(&paths.steam_api_so_path).unwrap();
            assert!(
                utils_sym.starts_with("SteamAPI_SteamUtils_v"),
                "unexpected utils symbol {utils_sym}"
            );
        }
    }

    struct FakeBackend {
        log: RefCell<Vec<String>>,
    }

    impl UgcBackend for FakeBackend {
        fn tick(&self) {
            self.log.borrow_mut().push("tick".into());
        }
        fn subscribe(&self, id: u64) -> u64 {
            self.log.borrow_mut().push(format!("sub {id}"));
            1000 + id
        }
        fn unsubscribe(&self, id: u64) -> u64 {
            self.log.borrow_mut().push(format!("unsub {id}"));
            2000 + id
        }
        fn poll_api_call(&self, handle: u64, kind: ApiCallKind) -> ApiCallStatus {
            match (handle, kind) {
                (1007, ApiCallKind::Subscribe) => ApiCallStatus::Ok,
                (1008, ApiCallKind::Subscribe) => ApiCallStatus::Pending,
                (2009, ApiCallKind::Unsubscribe) => ApiCallStatus::Failed(20),
                _ => ApiCallStatus::Unavailable,
            }
        }
        fn download(&self, id: u64) -> bool {
            id == 7
        }
        fn state(&self, id: u64) -> u32 {
            if id == 7 { ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED } else { 0 }
        }
        fn info(&self, id: u64) -> Option<(u64, u64)> {
            (id == 7).then_some((40, 100))
        }
    }

    #[test]
    fn published_file_sub_result_matches_steamworks_packing() {
        #[cfg(not(windows))]
        assert_eq!(std::mem::size_of::<PublishedFileSubResult>(), 12);
        #[cfg(windows)]
        assert_eq!(std::mem::size_of::<PublishedFileSubResult>(), 16);
    }

    #[test]
    fn helper_protocol_round_trips_every_request() {
        let backend = FakeBackend { log: RefCell::new(Vec::new()) };
        let input = concat!(
            "subb 7 8\n",
            "unsubb 9\n",
            "dlb 7 8\n",
            "poll 7 8\n",
            "calls 1007:s 1008:s 2009:u 99:s\n",
            "bogus\n",
            "subb x\n",
        );
        let mut out = Vec::new();
        serve(&backend, input.as_bytes(), &mut out).unwrap();
        // libsteam_api chatter may share the pipe, even glued to the front of a reply.
        let out = format!(
            "Setting breakpad minidump AppID = 294100\nSteamInternal_{}",
            String::from_utf8(out).unwrap()
        );
        let replies: Vec<_> = out.lines().filter_map(parse_reply).collect();
        assert_eq!(
            replies,
            vec![
                Ok("1007 1008".into()),
                Ok("2009".into()),
                Ok("10".into()),
                Ok("5:40/100 0:-".into()),
                Ok("o p f20 n".into()),
                Err("unknown request `bogus`".into()),
                Err("`subb` needs numeric workshop IDs".into()),
            ]
        );
        assert_eq!(
            *backend.log.borrow(),
            ["sub 7", "sub 8", "tick", "unsub 9", "tick", "tick", "tick", "tick"]
        );
    }

    struct MockConcurrentOps {
        workshop_dir: PathBuf,
        sub_batches: RefCell<Vec<Vec<u64>>>,
        unsub_batches: RefCell<Vec<Vec<u64>>>,
        dl_batches: RefCell<Vec<Vec<u64>>>,
        call_poll_count: RefCell<usize>,
        next_handle: RefCell<u64>,
        handle_to_wid: RefCell<HashMap<u64, u64>>,
        fail_first_sub_wid: Option<u64>,
        perm_fail_sub_wid: Option<(u64, i32)>,
        zero_handle_wid: Option<u64>,
        failed_once: RefCell<bool>,
        broken_after_calls: Option<usize>,
        poll_count: RefCell<usize>,
    }

    impl MockConcurrentOps {
        fn new(workshop_dir: PathBuf) -> Self {
            Self {
                workshop_dir,
                sub_batches: RefCell::new(Vec::new()),
                unsub_batches: RefCell::new(Vec::new()),
                dl_batches: RefCell::new(Vec::new()),
                call_poll_count: RefCell::new(0),
                next_handle: RefCell::new(100),
                handle_to_wid: RefCell::new(HashMap::new()),
                fail_first_sub_wid: None,
                perm_fail_sub_wid: None,
                zero_handle_wid: None,
                failed_once: RefCell::new(false),
                broken_after_calls: None,
                poll_count: RefCell::new(0),
            }
        }
    }

    impl UgcOps for MockConcurrentOps {
        fn is_broken(&self) -> bool {
            self.broken_after_calls
                .is_some_and(|limit| *self.poll_count.borrow() >= limit)
        }

        fn subscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            self.sub_batches.borrow_mut().push(wids.to_vec());
            wids.iter()
                .map(|&wid| {
                    if self.zero_handle_wid == Some(wid) {
                        return 0;
                    }
                    let mut h = self.next_handle.borrow_mut();
                    *h += 1;
                    let handle = *h;
                    self.handle_to_wid.borrow_mut().insert(handle, wid);
                    handle
                })
                .collect()
        }

        fn unsubscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            self.unsub_batches.borrow_mut().push(wids.to_vec());
            wids.iter()
                .map(|&wid| {
                    let mut h = self.next_handle.borrow_mut();
                    *h += 1;
                    let handle = *h;
                    self.handle_to_wid.borrow_mut().insert(handle, wid);
                    handle
                })
                .collect()
        }

        fn poll_calls(&self, calls: &[(u64, ApiCallKind)]) -> Vec<ApiCallStatus> {
            *self.call_poll_count.borrow_mut() += 1;
            calls
                .iter()
                .map(|&(handle, kind)| {
                    if kind == ApiCallKind::Subscribe {
                        if let Some((target, code)) = self.perm_fail_sub_wid
                            && self.handle_to_wid.borrow().get(&handle) == Some(&target)
                        {
                            return ApiCallStatus::Failed(code);
                        }
                        if let Some(target) = self.fail_first_sub_wid
                            && self.handle_to_wid.borrow().get(&handle) == Some(&target)
                            && !*self.failed_once.borrow()
                        {
                            *self.failed_once.borrow_mut() = true;
                            return ApiCallStatus::Failed(20); // k_EResultBusy
                        }
                    }
                    ApiCallStatus::Ok
                })
                .collect()
        }

        fn trigger_downloads(&self, wids: &[u64]) {
            self.dl_batches.borrow_mut().push(wids.to_vec());
            for &wid in wids {
                let about_dir = self.workshop_dir.join(wid.to_string()).join("About");
                let _ = fs::create_dir_all(&about_dir);
                let _ = fs::write(about_dir.join("About.xml"), "<ModMetaData/>");
            }
        }

        fn poll_items(&self, wids: &[u64]) -> Vec<ItemPoll> {
            *self.poll_count.borrow_mut() += 1;
            wids.iter()
                .map(|&wid| {
                    let has_about = find_about_xml(&self.workshop_dir.join(wid.to_string())).is_some();
                    ItemPoll {
                        state: if has_about {
                            ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED
                        } else {
                            0
                        },
                        download: None,
                    }
                })
                .collect()
        }
    }

    fn test_spec<'a>(
        removals: &'a [(u64, String)],
        installs: &'a [(u64, String)],
        dir: &'a Path,
        timeout: Duration,
    ) -> SyncBatchSpec<'a> {
        SyncBatchSpec {
            removals,
            installs,
            updates: &[],
            workshop_content_dir: Some(dir),
            uninstall_timeout: timeout,
            install_timeout: timeout,
            update_timeout: timeout,
        }
    }

    #[test]
    fn sync_batch_dispatches_removals_and_installs_concurrently_in_windows() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-concurrent-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let ops = MockConcurrentOps::new(dir.clone());

        let removals: Vec<(u64, String)> = (1..=4).map(|i| (i, format!("Rem {i}"))).collect();
        let installs: Vec<(u64, String)> = (101..=104).map(|i| (i, format!("Add {i}"))).collect();

        let mut removed = Vec::new();
        let mut installed = Vec::new();
        let mut flushes = 0usize;

        sync_batch_with_ops(
            &ops,
            &test_spec(&removals, &installs, &dir, Duration::from_secs(10)),
            Duration::ZERO,
            |_, _| {},
            |ev| match ev {
                SyncBatchEvent::RemovalDone(wid, res) => {
                    res.unwrap();
                    removed.push(wid);
                }
                SyncBatchEvent::InstallDone(wid, res) => {
                    res.unwrap();
                    installed.push(wid);
                }
                SyncBatchEvent::UpdateDone(_, _) => {}
                SyncBatchEvent::TickFlush => flushes += 1,
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(ops.unsub_batches.borrow().len(), 1);
        assert_eq!(ops.unsub_batches.borrow()[0], vec![1, 2, 3, 4]);
        assert_eq!(ops.sub_batches.borrow().len(), 1);
        assert_eq!(ops.sub_batches.borrow()[0], vec![101, 102, 103, 104]);
        assert_eq!(ops.dl_batches.borrow().len(), 1);
        assert_eq!(ops.dl_batches.borrow()[0], vec![101, 102, 103, 104]);
        assert_eq!(removed.len(), 4);
        assert_eq!(installed.len(), 4);
        assert_eq!(flushes, 1);
    }

    #[test]
    fn sync_batch_fails_fast_when_helper_disconnects() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-broken-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut ops = MockConcurrentOps::new(dir.clone());
        ops.broken_after_calls = Some(0);

        let removals = vec![(1, "Rem 1".into())];
        let installs = vec![(101, "Add 101".into())];
        let mut rem_errs = 0;
        let mut ins_errs = 0;

        sync_batch_with_ops(
            &ops,
            &test_spec(&removals, &installs, &dir, Duration::from_secs(180)),
            Duration::ZERO,
            |_, _| {},
            |ev| match ev {
                SyncBatchEvent::RemovalDone(_, Err(_)) => rem_errs += 1,
                SyncBatchEvent::InstallDone(_, Err(_)) => ins_errs += 1,
                _ => {}
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(rem_errs, 1);
        assert_eq!(ins_errs, 1);
    }

    #[test]
    fn sync_batch_retries_throttled_rpc_without_blocking_other_items() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-retry-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut ops = MockConcurrentOps::new(dir.clone());
        ops.fail_first_sub_wid = Some(201);

        let installs = vec![
            (201, "Throttled".into()),
            (202, "Fast A".into()),
            (203, "Fast B".into()),
        ];
        let mut order = Vec::new();

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_secs(10)),
            Duration::from_millis(10),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, res) = ev {
                    res.unwrap();
                    order.push(wid);
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(order.len(), 3);
        assert_eq!(order[2], 201, "throttled item retried after others finished");
        assert_eq!(ops.sub_batches.borrow().len(), 2);
        assert_eq!(ops.sub_batches.borrow()[0], vec![201, 202, 203]);
        assert_eq!(ops.sub_batches.borrow()[1], vec![201]);
    }

    #[test]
    fn sync_batch_fails_fast_on_permanent_eresult_and_zero_handle_keeps_utils_enabled() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-permfail-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut ops = MockConcurrentOps::new(dir.clone());
        // 301 gets permanent EResult::FileNotFound (9); 302 gets handle=0; 303..=315 exceed one window.
        ops.perm_fail_sub_wid = Some((301, 9));
        ops.zero_handle_wid = Some(302);

        let installs: Vec<(u64, String)> = (301..=315).map(|i| (i, format!("Mod {i}"))).collect();
        let mut failed_301 = false;
        let mut succeeded = 0usize;

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_secs(180)),
            Duration::ZERO,
            |_, _| {},
            |ev| match ev {
                SyncBatchEvent::InstallDone(301, Err(e)) => {
                    assert!(e.to_string().contains("EResult=9"));
                    failed_301 = true;
                }
                SyncBatchEvent::InstallDone(_, Ok(())) => succeeded += 1,
                _ => {}
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert!(failed_301, "permanent EResult=9 should fail fast");
        assert_eq!(succeeded, 14);
        // 301 was never retried or queued for download.
        assert_eq!(ops.sub_batches.borrow().len(), 2);
        assert!(!ops.dl_batches.borrow().iter().flatten().any(|&w| w == 301));
        // Second window still used ISteamUtils (handle=0 on 302 did not disable it).
        assert!(*ops.call_poll_count.borrow() >= 2);
    }

    #[test]
    fn update_watch_waits_for_a_seen_download_to_settle() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let timeout = Duration::from_secs(120);
        let clean = ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED;
        let mut w = UpdateWatch::new(t0);
        // Steam still reports the old copy as clean for a moment.
        assert_eq!(w.observe(clean, None, at(100), timeout), UpdateVerdict::Waiting { retrigger: false });
        let busy = clean | ITEM_STATE_NEEDS_UPDATE | ITEM_STATE_DOWNLOADING;
        assert_eq!(w.observe(busy, Some((10, 100)), at(500), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(2000), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(3100), timeout), UpdateVerdict::Done(true));
    }

    #[test]
    fn update_watch_retriggers_once_then_accepts_a_quiet_item() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let timeout = Duration::from_secs(120);
        let clean = ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED;
        let mut w = UpdateWatch::new(t0);
        assert_eq!(w.observe(clean, None, at(1), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(4), timeout), UpdateVerdict::Waiting { retrigger: true });
        assert_eq!(w.observe(clean, None, at(5), timeout), UpdateVerdict::Waiting { retrigger: false });
        assert_eq!(w.observe(clean, None, at(9), timeout), UpdateVerdict::Done(false));
    }

    #[test]
    fn update_watch_gives_up_without_progress() {
        let t0 = Instant::now();
        let pending = ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED | ITEM_STATE_DOWNLOAD_PENDING;
        let mut w = UpdateWatch::new(t0);
        let timeout = Duration::from_secs(60);
        assert!(matches!(w.observe(pending, Some((5, 10)), t0 + Duration::from_secs(30), timeout), UpdateVerdict::Waiting { .. }));
        assert!(matches!(w.observe(pending, Some((5, 10)), t0 + Duration::from_secs(80), timeout), UpdateVerdict::Waiting { .. }));
        assert_eq!(w.observe(pending, Some((5, 10)), t0 + Duration::from_secs(91), timeout), UpdateVerdict::Stalled);
    }

    #[test]
    fn elf_parser_rejects_overflowing_section_headers_without_panicking() {
        let mut buf = vec![0u8; 128];
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 2; // 64-bit
        buf[5] = 1; // little-endian
        buf[40..48].copy_from_slice(&64u64.to_le_bytes()); // e_shoff = 64
        buf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize = 64
        buf[60..62].copy_from_slice(&1u16.to_le_bytes()); // e_shnum = 1
        // Section 0: SHT_DYNSYM with overflowing sh_offset / sh_size
        buf[68..72].copy_from_slice(&11u32.to_le_bytes()); // SHT_DYNSYM
        buf[88..96].copy_from_slice(&u64::MAX.to_le_bytes()); // sh_offset
        buf[96..104].copy_from_slice(&1024u64.to_le_bytes()); // sh_size
        buf[104..108].copy_from_slice(&0u32.to_le_bytes()); // sh_link
        buf[120..128].copy_from_slice(&24u64.to_le_bytes()); // sh_entsize
        assert_eq!(parse_elf64_dynsym_for_ugc(&buf), None);
    }

    /// Models Steam's real serial Workshop downloader: only the active front-of-queue
    /// item reports `ITEM_STATE_DOWNLOADING` and advancing byte counts while queued
    /// siblings wait in `DOWNLOAD_PENDING` with `download: None`.
    struct SerialDownloadOps {
        workshop_dir: PathBuf,
        queue: RefCell<Vec<u64>>,
        progress: RefCell<HashMap<u64, u64>>,
        /// Total steps required per item before its `About.xml` lands on disk.
        steps_needed: HashMap<u64, u64>,
        /// If set, this item stays stuck at byte 10 forever while active.
        stuck_wid: Option<u64>,
        /// Optional item that is an update (already installed on disk).
        update_wids: std::collections::HashSet<u64>,
        /// Track every `trigger_downloads` batch sent.
        dl_batches: RefCell<Vec<Vec<u64>>>,
        next_handle: RefCell<u64>,
        /// When true, queued items report `ITEM_STATE_SUBSCRIBED` (no DOWNLOAD_PENDING)
        /// to exercise retrigger logic while another item is actively downloading.
        drop_pending_flag_when_queued: bool,
        /// Optional time threshold for advancing progress (simulating slow download/validation).
        step_interval: Duration,
        last_step: RefCell<Instant>,
    }

    impl SerialDownloadOps {
        fn new(
            workshop_dir: PathBuf,
            steps_needed: HashMap<u64, u64>,
            step_interval: Duration,
        ) -> Self {
            Self {
                workshop_dir,
                queue: RefCell::new(Vec::new()),
                progress: RefCell::new(HashMap::new()),
                steps_needed,
                stuck_wid: None,
                update_wids: std::collections::HashSet::new(),
                dl_batches: RefCell::new(Vec::new()),
                next_handle: RefCell::new(500),
                drop_pending_flag_when_queued: false,
                step_interval,
                last_step: RefCell::new(Instant::now()),
            }
        }
    }

    impl UgcOps for SerialDownloadOps {
        fn is_broken(&self) -> bool {
            false
        }

        fn subscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            wids.iter()
                .map(|_| {
                    let mut h = self.next_handle.borrow_mut();
                    *h += 1;
                    *h
                })
                .collect()
        }

        fn unsubscribe_many(&self, wids: &[u64]) -> Vec<u64> {
            self.subscribe_many(wids)
        }

        fn poll_calls(&self, calls: &[(u64, ApiCallKind)]) -> Vec<ApiCallStatus> {
            vec![ApiCallStatus::Ok; calls.len()]
        }

        fn trigger_downloads(&self, wids: &[u64]) {
            self.dl_batches.borrow_mut().push(wids.to_vec());
            let mut q = self.queue.borrow_mut();
            for &wid in wids {
                if !q.contains(&wid) {
                    q.push(wid);
                }
            }
        }

        fn poll_items(&self, wids: &[u64]) -> Vec<ItemPoll> {
            let now = Instant::now();
            // Drop any stuck item from the front of the queue once the caller stopped polling it.
            {
                let mut q = self.queue.borrow_mut();
                while let Some(&front) = q.first() {
                    if !wids.contains(&front) && self.stuck_wid == Some(front) {
                        q.remove(0);
                        *self.last_step.borrow_mut() = now;
                    } else {
                        break;
                    }
                }
            }

            let active = self.queue.borrow().first().copied();
            if let Some(front) = active {
                let mut last = self.last_step.borrow_mut();
                if now.duration_since(*last) >= self.step_interval {
                    *last = now;
                    if self.stuck_wid == Some(front) {
                        self.progress.borrow_mut().entry(front).or_insert(10);
                    } else {
                        let need = self.steps_needed.get(&front).copied().unwrap_or(2);
                        let mut prog = self.progress.borrow_mut();
                        let cur = prog.entry(front).or_insert(0);
                        *cur += 1;
                        if *cur >= need {
                            if !self.update_wids.contains(&front) {
                                let about_dir =
                                    self.workshop_dir.join(front.to_string()).join("About");
                                let _ = fs::create_dir_all(&about_dir);
                                let _ = fs::write(about_dir.join("About.xml"), "<ModMetaData/>");
                            }
                            self.queue.borrow_mut().remove(0);
                        }
                    }
                }
            }

            let q = self.queue.borrow();
            let active_now = q.first().copied();
            let prog = self.progress.borrow();
            wids.iter()
                .map(|&wid| {
                    let is_update = self.update_wids.contains(&wid);
                    if active_now == Some(wid) {
                        let need = self.steps_needed.get(&wid).copied().unwrap_or(2).max(1);
                        let got = prog.get(&wid).copied().unwrap_or(0).min(need);
                        let base = if is_update {
                            ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED | ITEM_STATE_NEEDS_UPDATE
                        } else {
                            ITEM_STATE_SUBSCRIBED
                        };
                        ItemPoll {
                            state: base | ITEM_STATE_DOWNLOADING,
                            download: Some((got * 100, need * 100)),
                        }
                    } else if q.contains(&wid) {
                        let base = if is_update {
                            ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED | ITEM_STATE_NEEDS_UPDATE
                        } else {
                            ITEM_STATE_SUBSCRIBED
                        };
                        let state = if self.drop_pending_flag_when_queued {
                            base
                        } else {
                            base | ITEM_STATE_DOWNLOAD_PENDING
                        };
                        ItemPoll { state, download: None }
                    } else {
                        ItemPoll {
                            state: ITEM_STATE_SUBSCRIBED | ITEM_STATE_INSTALLED,
                            download: None,
                        }
                    }
                })
                .collect()
        }
    }

    #[test]
    fn sync_batch_does_not_timeout_queued_installs_while_another_item_progresses() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-serial-queue-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        // Item 101 takes 12 steps * 15ms = 180ms (> 90ms install_timeout) while making steady progress.
        // Queued items 102 and 103 sit in DOWNLOAD_PENDING with 0 bytes until 101 finishes.
        let steps = HashMap::from([(101, 12), (102, 2), (103, 2)]);
        let ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_millis(15));

        let installs = vec![
            (101, "Slow Mod".into()),
            (102, "Queued Mod A".into()),
            (103, "Queued Mod B".into()),
        ];
        let mut ok_ids = Vec::new();
        let mut failed_ids = Vec::new();

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_millis(90)),
            Duration::from_millis(5),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, res) = ev {
                    match res {
                        Ok(()) => ok_ids.push(wid),
                        Err(e) => failed_ids.push((wid, e.to_string())),
                    }
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert!(
            failed_ids.is_empty(),
            "queued installs should not time out while another item is actively progressing: {failed_ids:?}"
        );
        assert_eq!(ok_ids, vec![101, 102, 103]);
    }

    #[test]
    fn sync_batch_stalled_active_download_fails_without_killing_queued_siblings() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-stuck-front-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 10), (102, 2)]);
        let mut ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_millis(15));
        ops.stuck_wid = Some(101);

        let installs = vec![(101, "Stuck Mod".into()), (102, "Healthy Queued Mod".into())];
        let mut ok_ids = Vec::new();
        let mut failed_ids = Vec::new();

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_millis(80)),
            Duration::from_millis(5),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, res) = ev {
                    match res {
                        Ok(()) => ok_ids.push(wid),
                        Err(_) => failed_ids.push(wid),
                    }
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(failed_ids, vec![101], "stuck active download must time out");
        assert_eq!(
            ok_ids,
            vec![102],
            "queued sibling should get a fresh window and succeed after stuck item fails"
        );
    }

    #[test]
    fn sync_batch_all_stalled_items_still_time_out() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-all-stalled-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 100), (102, 100)]);
        // Step interval far larger than timeout -> zero progress anywhere.
        let ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_secs(10));

        let installs = vec![(101, "Stalled A".into()), (102, "Stalled B".into())];
        let mut failed_ids = Vec::new();

        sync_batch_with_ops(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_millis(60)),
            Duration::from_millis(5),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, Err(_)) = ev {
                    failed_ids.push(wid);
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        failed_ids.sort();
        assert_eq!(failed_ids, vec![101, 102]);
    }

    #[test]
    fn sync_batch_does_not_preempt_active_download_with_queued_retriggers() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-no-preempt-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 6), (102, 2), (103, 2)]);
        let mut ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_millis(15));
        // Queued items do not advertise DOWNLOAD_PENDING, which previously caused
        // a retrigger storm of `DownloadItem(..., high_priority=true)` every interval.
        ops.drop_pending_flag_when_queued = true;

        let installs = vec![
            (101, "Active Mod".into()),
            (102, "Queued A".into()),
            (103, "Queued B".into()),
        ];
        let mut ok_ids = Vec::new();

        sync_batch_core(
            &ops,
            &test_spec(&[], &installs, &dir, Duration::from_millis(200)),
            Duration::from_millis(5),
            Duration::from_millis(20),
            |_, _| {},
            |ev| {
                if let SyncBatchEvent::InstallDone(wid, Ok(())) = ev {
                    ok_ids.push(wid);
                }
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(ok_ids, vec![101, 102, 103]);
        // Only the initial subscribe-completion trigger batch should have fired;
        // no high-priority retriggers should have preempted 101 while it was downloading.
        assert_eq!(
            ops.dl_batches.borrow().len(),
            1,
            "unexpected retrigger batches while an item was actively downloading: {:?}",
            *ops.dl_batches.borrow()
        );
    }

    #[test]
    fn sync_batch_does_not_timeout_queued_updates_while_install_progresses() {
        let dir = std::env::temp_dir().join(format!(
            "progressionupdt-ugc-queued-update-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let steps = HashMap::from([(101, 10), (201, 2)]);
        let mut ops = SerialDownloadOps::new(dir.clone(), steps, Duration::from_millis(15));
        ops.update_wids.insert(201);

        let installs = vec![(101, "Slow New Mod".into())];
        let updates = vec![(201, "Queued Update".into())];
        let spec = SyncBatchSpec {
            removals: &[],
            installs: &installs,
            updates: &updates,
            workshop_content_dir: Some(&dir),
            uninstall_timeout: Duration::from_millis(80),
            install_timeout: Duration::from_millis(80),
            update_timeout: Duration::from_millis(80),
        };
        let mut install_ok = false;
        let mut update_ok = None;

        sync_batch_core(
            &ops,
            &spec,
            Duration::from_millis(5),
            Duration::from_secs(4),
            |_, _| {},
            |ev| match ev {
                SyncBatchEvent::InstallDone(101, Ok(())) => install_ok = true,
                SyncBatchEvent::UpdateDone(201, res) => update_ok = Some(res),
                _ => {}
            },
        );

        let _ = fs::remove_dir_all(&dir);
        assert!(install_ok);
        assert!(
            matches!(update_ok, Some(Ok(true))),
            "queued update should succeed after slow install finishes, got: {update_ok:?}"
        );
    }
}
