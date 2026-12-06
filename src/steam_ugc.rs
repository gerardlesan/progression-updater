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
        Ok(Self {
            ugc_ptr,
            utils,
            subscribe_fn,
            unsubscribe_fn,
            download_fn,
            get_state_fn,
            get_download_info_fn,
            run_callbacks_fn,
            shutdown_fn,
        })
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
            // `IsAPICallCompleted` already confirmed completion without IPC failure.
            return ApiCallStatus::Ok;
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

/// Answers one request line; `Err` carries the message for an `err` reply.
fn handle_request(backend: &impl UgcBackend, line: &str) -> std::result::Result<String, String> {
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or_default();
    let parse_one = |next: Option<&str>| match next.map(str::parse::<u64>) {
        Some(Ok(n)) => Ok(n),
        _ => Err(format!("`{cmd}` needs a number")),
    };
    match cmd {
        "tick" => {
            backend.tick();
            Ok(String::new())
        }
        "sub" => {
            let h = backend.subscribe(parse_one(parts.next())?);
            backend.tick();
            Ok(h.to_string())
        }
        "unsub" => {
            let h = backend.unsubscribe(parse_one(parts.next())?);
            backend.tick();
            Ok(h.to_string())
        }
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
        "dl" => Ok(if backend.download(parse_one(parts.next())?) {
            "1"
        } else {
            "0"
        }
        .into()),
        "dlb" => {
            let ids = parse_u64_list(cmd, parts)?;
            let mut flags = String::with_capacity(ids.len());
            for id in ids {
                flags.push(if backend.download(id) { '1' } else { '0' });
            }
            backend.tick();
            Ok(flags)
        }
        "state" => Ok(backend.state(parse_one(parts.next())?).to_string()),
        "info" => Ok(match backend.info(parse_one(parts.next())?) {
            Some((done, total)) => format!("{done} {total}"),
            None => "none".into(),
        }),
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

impl UgcOps for SteamUgcSession {
    fn is_broken(&self) -> bool {
        self.link.borrow().broken
    }

    fn subscribe_many(&self, wids: &[u64]) -> Vec<u64> {
        let mut out = Vec::with_capacity(wids.len());
        for chunk in wids.chunks(HELPER_BATCH_CHUNK) {
            let mut cmd = String::from("subb");
            for wid in chunk {
                cmd.push(' ');
                cmd.push_str(&wid.to_string());
            }
            if let Some(payload) = self.call(&cmd) {
                let mut parsed = payload.split_whitespace().map(|s| s.parse::<u64>().unwrap_or(0));
                for _ in chunk {
                    out.push(parsed.next().unwrap_or(0));
                }
            } else {
                out.extend(std::iter::repeat_n(0, chunk.len()));
            }
        }
        out
    }

    fn unsubscribe_many(&self, wids: &[u64]) -> Vec<u64> {
        let mut out = Vec::with_capacity(wids.len());
        for chunk in wids.chunks(HELPER_BATCH_CHUNK) {
            let mut cmd = String::from("unsubb");
            for wid in chunk {
                cmd.push(' ');
                cmd.push_str(&wid.to_string());
            }
            if let Some(payload) = self.call(&cmd) {
                let mut parsed = payload.split_whitespace().map(|s| s.parse::<u64>().unwrap_or(0));
                for _ in chunk {
                    out.push(parsed.next().unwrap_or(0));
                }
            } else {
                out.extend(std::iter::repeat_n(0, chunk.len()));
            }
        }
        out
    }

    fn poll_calls(&self, calls: &[(u64, ApiCallKind)]) -> Vec<ApiCallStatus> {
        let mut out = Vec::with_capacity(calls.len());
        for chunk in calls.chunks(HELPER_BATCH_CHUNK) {
            let mut cmd = String::from("calls");
            for &(handle, kind) in chunk {
                cmd.push(' ');
                cmd.push_str(&handle.to_string());
                cmd.push(':');
                cmd.push(match kind {
                    ApiCallKind::Subscribe => 's',
                    ApiCallKind::Unsubscribe => 'u',
                });
            }
            if let Some(payload) = self.call(&cmd) {
                let mut parsed = payload.split_whitespace().map(parse_call_status_token);
                for _ in chunk {
                    out.push(parsed.next().unwrap_or(ApiCallStatus::Unavailable));
                }
            } else {
                out.extend(std::iter::repeat_n(ApiCallStatus::Unavailable, chunk.len()));
            }
        }
        out
    }

    fn trigger_downloads(&self, wids: &[u64]) {
        for chunk in wids.chunks(HELPER_BATCH_CHUNK) {
            let mut cmd = String::from("dlb");
            for wid in chunk {
                cmd.push(' ');
                cmd.push_str(&wid.to_string());
            }
            let _ = self.call(&cmd);
        }
    }

    fn poll_items(&self, wids: &[u64]) -> Vec<ItemPoll> {
        let mut out = Vec::with_capacity(wids.len());
        for chunk in wids.chunks(HELPER_BATCH_CHUNK) {
            let mut cmd = String::from("poll");
            for wid in chunk {
                cmd.push(' ');
                cmd.push_str(&wid.to_string());
            }
            if let Some(payload) = self.call(&cmd) {
                let mut parsed = payload.split_whitespace().map(parse_poll_token);
                for _ in chunk {
                    out.push(parsed.next().unwrap_or_default());
                }
            } else {
                out.extend(std::iter::repeat_n(ItemPoll::default(), chunk.len()));
            }
        }
        out
    }
}

fn retry_backoff(attempts: u8) -> Duration {
    match attempts {
        0 | 1 => Duration::from_millis(1200),
        _ => Duration::from_millis(2500),
    }
}

enum RemovalPhase {
    Queued {
        ready_at: Instant,
        attempts: u8,
    },
    Unsubscribing {
        handle: u64,
        sent_at: Instant,
        attempts: u8,
    },
    Settling {
        started_at: Instant,
        unsubscribed_since: Option<Instant>,
        rpc_confirmed: bool,
    },
}

struct PendingRemoval {
    workshop_id: u64,
    title: String,
    created_at: Instant,
    retried_in_settle: bool,
    phase: RemovalPhase,
}

enum InstallPhase {
    Queued {
        ready_at: Instant,
        attempts: u8,
    },
    Subscribing {
        handle: u64,
        sent_at: Instant,
        attempts: u8,
    },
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

fn sync_batch_with_ops<O, P, C>(
    ops: &O,
    removals: &[(u64, String)],
    installs: &[(u64, String)],
    updates: &[(u64, String)],
    workshop_content_dir: &Path,
    uninstall_timeout: Duration,
    install_timeout: Duration,
    update_timeout: Duration,
    poll_interval: Duration,
    mut on_progress: P,
    mut on_event: C,
) where
    O: UgcOps,
    P: FnMut(f32, String),
    C: FnMut(SyncBatchEvent),
{
    let total = removals.len() + installs.len() + updates.len();
    if total == 0 {
        return;
    }

    let start = Instant::now();
    let mut pending_removals: Vec<PendingRemoval> = removals
        .iter()
        .map(|(wid, title)| PendingRemoval {
            workshop_id: *wid,
            title: title.clone(),
            created_at: start,
            retried_in_settle: false,
            phase: RemovalPhase::Queued {
                ready_at: start,
                attempts: 0,
            },
        })
        .collect();
    let mut pending_installs: Vec<PendingInstall> = installs
        .iter()
        .map(|(wid, title)| PendingInstall {
            workshop_id: *wid,
            title: title.clone(),
            retried_subscribe: false,
            phase: InstallPhase::Queued {
                ready_at: start,
                attempts: 0,
            },
        })
        .collect();
    let mut pending_updates: Vec<PendingUpdate> = updates
        .iter()
        .map(|(wid, title)| PendingUpdate {
            workshop_id: *wid,
            title: title.clone(),
            watch: UpdateWatch::new(start),
        })
        .collect();

    // Queue all updates immediately in one batched helper call so Steam starts them right away.
    if !pending_updates.is_empty() {
        let update_wids: Vec<u64> = pending_updates.iter().map(|u| u.workshop_id).collect();
        ops.trigger_downloads(&update_wids);
    }

    let mut finished = 0usize;
    let mut utils_available = true;
    let mut next_fallback_dispatch = start;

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
        let in_flight_removals = pending_removals
            .iter()
            .filter(|r| matches!(r.phase, RemovalPhase::Unsubscribing { .. }))
            .count();
        let in_flight_installs = pending_installs
            .iter()
            .filter(|i| matches!(i.phase, InstallPhase::Subscribing { .. }))
            .count();
        let in_flight = in_flight_removals + in_flight_installs;

        let can_dispatch = if utils_available {
            in_flight < MAX_IN_FLIGHT_RPC
        } else {
            now >= next_fallback_dispatch && in_flight == 0
        };

        if can_dispatch {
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
            let mut rem_indices = Vec::new();
            let mut ins_indices = Vec::new();
            let mut ri = 0;
            let mut ii = 0;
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
                    .map(|&idx| pending_removals[idx].workshop_id)
                    .collect();
                let handles = ops.unsubscribe_many(&wids);
                for (idx, handle) in rem_indices.into_iter().zip(handles) {
                    let prev_attempts = match pending_removals[idx].phase {
                        RemovalPhase::Queued { attempts, .. } => attempts,
                        _ => 0,
                    };
                    if utils_available && handle != 0 {
                        pending_removals[idx].phase = RemovalPhase::Unsubscribing {
                            handle,
                            sent_at: now,
                            attempts: prev_attempts + 1,
                        };
                    } else {
                        utils_available = false;
                        pending_removals[idx].phase = RemovalPhase::Settling {
                            started_at: now,
                            unsubscribed_since: None,
                            rpc_confirmed: false,
                        };
                    }
                }
                if !utils_available {
                    next_fallback_dispatch = now + FALLBACK_DISPATCH_PACING;
                }
            }

            if !ins_indices.is_empty() {
                let wids: Vec<u64> = ins_indices
                    .iter()
                    .map(|&idx| pending_installs[idx].workshop_id)
                    .collect();
                let handles = ops.subscribe_many(&wids);
                let mut fallback_dl = Vec::new();
                for (idx, handle) in ins_indices.into_iter().zip(handles) {
                    let prev_attempts = match pending_installs[idx].phase {
                        InstallPhase::Queued { attempts, .. } => attempts,
                        _ => 0,
                    };
                    if utils_available && handle != 0 {
                        pending_installs[idx].phase = InstallPhase::Subscribing {
                            handle,
                            sent_at: now,
                            attempts: prev_attempts + 1,
                        };
                    } else {
                        utils_available = false;
                        fallback_dl.push(pending_installs[idx].workshop_id);
                        pending_installs[idx].phase = InstallPhase::Downloading {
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
                    next_fallback_dispatch = now + FALLBACK_DISPATCH_PACING;
                }
            }
        }

        // 2. Poll all in-flight Subscribe / Unsubscribe RPC handles in one batched call.
        let mut rpc_queries: Vec<(u64, ApiCallKind)> = Vec::new();
        let mut rpc_rem_map: Vec<usize> = Vec::new();
        let mut rpc_ins_map: Vec<usize> = Vec::new();
        for (idx, r) in pending_removals.iter().enumerate() {
            if let RemovalPhase::Unsubscribing { handle, .. } = r.phase {
                rpc_queries.push((handle, ApiCallKind::Unsubscribe));
                rpc_rem_map.push(idx);
            }
        }
        for (idx, i) in pending_installs.iter().enumerate() {
            if let InstallPhase::Subscribing { handle, .. } = i.phase {
                rpc_queries.push((handle, ApiCallKind::Subscribe));
                rpc_ins_map.push(idx);
            }
        }

        let mut newly_subscribed_dls: Vec<u64> = Vec::new();
        if !rpc_queries.is_empty() {
            let statuses = ops.poll_calls(&rpc_queries);
            let rem_count = rpc_rem_map.len();
            for (pos, &idx) in rpc_rem_map.iter().enumerate() {
                let status = statuses.get(pos).copied().unwrap_or(ApiCallStatus::Unavailable);
                let (sent_at, attempts) = match pending_removals[idx].phase {
                    RemovalPhase::Unsubscribing {
                        sent_at, attempts, ..
                    } => (sent_at, attempts),
                    _ => continue,
                };
                match status {
                    ApiCallStatus::Ok => {
                        pending_removals[idx].phase = RemovalPhase::Settling {
                            started_at: now,
                            unsubscribed_since: None,
                            rpc_confirmed: true,
                        };
                    }
                    ApiCallStatus::Unavailable => {
                        utils_available = false;
                        pending_removals[idx].phase = RemovalPhase::Settling {
                            started_at: now,
                            unsubscribed_since: None,
                            rpc_confirmed: false,
                        };
                    }
                    ApiCallStatus::Failed(_) if attempts < 3 => {
                        pending_removals[idx].phase = RemovalPhase::Queued {
                            ready_at: now + retry_backoff(attempts),
                            attempts,
                        };
                    }
                    ApiCallStatus::Failed(_) => {
                        pending_removals[idx].retried_in_settle = true;
                        pending_removals[idx].phase = RemovalPhase::Settling {
                            started_at: now,
                            unsubscribed_since: None,
                            rpc_confirmed: false,
                        };
                    }
                    ApiCallStatus::Pending if now.duration_since(sent_at) > RPC_TIMEOUT => {
                        pending_removals[idx].phase = RemovalPhase::Settling {
                            started_at: now,
                            unsubscribed_since: None,
                            rpc_confirmed: false,
                        };
                    }
                    ApiCallStatus::Pending => {}
                }
            }

            for (offset, &idx) in rpc_ins_map.iter().enumerate() {
                let status = statuses
                    .get(rem_count + offset)
                    .copied()
                    .unwrap_or(ApiCallStatus::Unavailable);
                let (sent_at, attempts) = match pending_installs[idx].phase {
                    InstallPhase::Subscribing {
                        sent_at, attempts, ..
                    } => (sent_at, attempts),
                    _ => continue,
                };
                match status {
                    ApiCallStatus::Ok => {
                        newly_subscribed_dls.push(pending_installs[idx].workshop_id);
                        pending_installs[idx].phase = InstallPhase::Downloading {
                            queued_at: now,
                            last_progress_at: now,
                            last_trigger_at: now,
                            last_bytes: 0,
                            fraction: 0.12,
                        };
                    }
                    ApiCallStatus::Unavailable => {
                        utils_available = false;
                        newly_subscribed_dls.push(pending_installs[idx].workshop_id);
                        pending_installs[idx].phase = InstallPhase::Downloading {
                            queued_at: now,
                            last_progress_at: now,
                            last_trigger_at: now,
                            last_bytes: 0,
                            fraction: 0.12,
                        };
                    }
                    ApiCallStatus::Failed(_) if attempts < 3 => {
                        pending_installs[idx].phase = InstallPhase::Queued {
                            ready_at: now + retry_backoff(attempts),
                            attempts,
                        };
                    }
                    ApiCallStatus::Failed(_) => {
                        newly_subscribed_dls.push(pending_installs[idx].workshop_id);
                        pending_installs[idx].retried_subscribe = true;
                        pending_installs[idx].phase = InstallPhase::Downloading {
                            queued_at: now,
                            last_progress_at: now,
                            last_trigger_at: now,
                            last_bytes: 0,
                            fraction: 0.10,
                        };
                    }
                    ApiCallStatus::Pending if now.duration_since(sent_at) > RPC_TIMEOUT => {
                        newly_subscribed_dls.push(pending_installs[idx].workshop_id);
                        pending_installs[idx].phase = InstallPhase::Downloading {
                            queued_at: now,
                            last_progress_at: now,
                            last_trigger_at: now,
                            last_bytes: 0,
                            fraction: 0.10,
                        };
                    }
                    ApiCallStatus::Pending => {}
                }
            }
        }

        if !newly_subscribed_dls.is_empty() {
            ops.trigger_downloads(&newly_subscribed_dls);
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

        let mut completed_this_tick = false;
        let mut retrigger_dls: Vec<u64> = Vec::new();
        let mut active_frac_sum = 0.0f32;
        let mut active_downloads = 0usize;
        let mut spotlight_dl: Option<(bool, String, u64, u64)> = None; // (is_update, title, got, tot)

        // 3a. Evaluate settling removals.
        let mut rem_done: Vec<(usize, Result<()>)> = Vec::new();
        for (pos, &idx) in poll_rem_indices.iter().enumerate() {
            let poll = polls.get(pos).copied().unwrap_or_default();
            let wid = pending_removals[idx].workshop_id;
            let created_at = pending_removals[idx].created_at;
            let retried = pending_removals[idx].retried_in_settle;
            let state = poll.state;
            let still_subscribed = (state & ITEM_STATE_SUBSCRIBED) != 0;

            let mut requeue = false;
            if let RemovalPhase::Settling {
                started_at,
                unsubscribed_since,
                rpc_confirmed,
            } = &mut pending_removals[idx].phase
            {
                if !still_subscribed {
                    let mod_dir = workshop_content_dir.join(wid.to_string());
                    let settle_needed = if *rpc_confirmed {
                        CONFIRMED_UNSUB_SETTLE
                    } else {
                        FALLBACK_UNSUB_SETTLE
                    };
                    let ready = !mod_dir.exists()
                        || now.duration_since(*unsubscribed_since.get_or_insert(now))
                            >= settle_needed;
                    if ready {
                        rem_done.push((idx, Ok(())));
                        continue;
                    }
                    active_frac_sum += 0.85;
                } else {
                    *unsubscribed_since = None;
                    if !retried && now.duration_since(*started_at) > Duration::from_secs(4) {
                        requeue = true;
                    }
                    active_frac_sum += 0.50;
                }

                if now.duration_since(created_at) > uninstall_timeout {
                    if !still_subscribed {
                        rem_done.push((idx, Ok(())));
                    } else {
                        rem_done.push((
                            idx,
                            Err(anyhow!(
                                "timed out waiting for Steam to unsubscribe Workshop item {wid} (state=0x{state:x})"
                            )),
                        ));
                    }
                    continue;
                }
            }
            if requeue {
                pending_removals[idx].retried_in_settle = true;
                pending_removals[idx].phase = RemovalPhase::Queued {
                    ready_at: now,
                    attempts: 1,
                };
            }
        }
        for (idx, res) in rem_done.into_iter().rev() {
            let done_item = pending_removals.remove(idx);
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::RemovalDone(done_item.workshop_id, res));
        }

        // 3b. Evaluate downloading installs.
        let ins_poll_offset = poll_rem_indices.len();
        let mut ins_done: Vec<(usize, Result<()>)> = Vec::new();
        for (pos, &idx) in poll_ins_indices.iter().enumerate() {
            let poll = polls.get(ins_poll_offset + pos).copied().unwrap_or_default();
            let wid = pending_installs[idx].workshop_id;
            let state = poll.state;
            let dl = poll.download;
            let is_downloading =
                (state & (ITEM_STATE_DOWNLOADING | ITEM_STATE_DOWNLOAD_PENDING)) != 0;
            let is_installed = (state & ITEM_STATE_INSTALLED) != 0
                && (state & ITEM_STATE_NEEDS_UPDATE) == 0
                && !is_downloading;

            let mod_dir = workshop_content_dir.join(wid.to_string());
            if find_about_xml(&mod_dir).is_some() && !is_downloading {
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
                } else if now.duration_since(*queued_at) > Duration::from_secs(4)
                    && !is_downloading
                    && (state & ITEM_STATE_INSTALLED) == 0
                    && now.duration_since(*last_trigger_at) >= Duration::from_secs(4)
                {
                    retrigger_dls.push(wid);
                    *last_trigger_at = now;
                }

                if now.duration_since(*last_progress_at) > install_timeout {
                    ins_done.push((
                        idx,
                        Err(anyhow!(
                            "timed out waiting for Steam to download Workshop item {wid} (state=0x{state:x})"
                        )),
                    ));
                    continue;
                }
            }
            if resub {
                pending_installs[idx].retried_subscribe = true;
                pending_installs[idx].phase = InstallPhase::Queued {
                    ready_at: now,
                    attempts: 1,
                };
            }
        }
        for (idx, res) in ins_done.into_iter().rev() {
            let done_item = pending_installs.remove(idx);
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::InstallDone(done_item.workshop_id, res));
        }

        // 3c. Evaluate updates.
        let mut upd_done: Vec<(usize, Result<bool>)> = Vec::new();
        for (pos, u) in pending_updates.iter_mut().enumerate() {
            let poll = polls
                .get(update_poll_offset + pos)
                .copied()
                .unwrap_or_default();
            match u.watch.observe(poll.state, poll.download, now, update_timeout) {
                UpdateVerdict::Waiting { retrigger } => {
                    if retrigger {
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
                    upd_done.push((pos, Ok(downloaded)));
                }
                UpdateVerdict::Stalled => {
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

        // Add fractional progress for items still in Queued/Subscribing/Unsubscribing.
        for r in &pending_removals {
            if matches!(r.phase, RemovalPhase::Unsubscribing { .. }) {
                active_frac_sum += 0.25;
            }
        }
        for i in &pending_installs {
            if matches!(i.phase, InstallPhase::Subscribing { .. }) {
                active_frac_sum += 0.08;
            }
        }

        let remaining = pending_removals.len() + pending_installs.len() + pending_updates.len();
        let overall = ((finished as f32 + active_frac_sum) / total as f32).clamp(0.0, 1.0);
        let done_plus = (finished + 1).min(total);
        let label = if let Some((is_update, title, got, tot)) = spotlight_dl {
            let verb = if is_update { "Updating" } else { "Downloading" };
            let extra = if active_downloads > 1 {
                format!(" (+{} active)", active_downloads - 1)
            } else if remaining > 1 {
                format!(" (+{} queued)", remaining - 1)
            } else {
                String::new()
            };
            format!(
                "{verb} {done_plus}/{total}: {title} ({:.1}/{:.1} MB){extra}",
                got as f64 / (1024.0 * 1024.0),
                tot as f64 / (1024.0 * 1024.0)
            )
        } else {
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
                let extra = if pending_removals.len() > 1 {
                    format!(" (+{} queued)", pending_removals.len() - 1)
                } else {
                    String::new()
                };
                format!("Removing {done_plus}/{total}: {}{extra}", first.title)
            } else if let Some(first) = pending_installs.first() {
                let extra = if pending_installs.len() > 1 {
                    format!(" (+{} queued)", pending_installs.len() - 1)
                } else {
                    String::new()
                };
                format!("Installing {done_plus}/{total}: {}{extra}", first.title)
            } else if let Some(first) = pending_updates.first() {
                let extra = if pending_updates.len() > 1 {
                    format!(" (+{} queued)", pending_updates.len() - 1)
                } else {
                    String::new()
                };
                format!("Updating {done_plus}/{total}: {}{extra}", first.title)
            } else {
                format!("Completed {total}/{total}")
            }
        };
        on_progress(overall, label);

        if remaining > 0 && !poll_interval.is_zero() {
            thread::sleep(poll_interval);
        }
    }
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

    /// Runs removals, installations, and updates concurrently inside one Steamworks
    /// loop using a sliding window of async `SubscribeItem`/`UnsubscribeItem` RPCs
    /// and batched helper polling.
    pub fn sync_batch<P, C>(
        &self,
        removals: &[(u64, String)],
        installs: &[(u64, String)],
        updates: &[(u64, String)],
        workshop_content_dir: &Path,
        uninstall_timeout: Duration,
        install_timeout: Duration,
        update_timeout: Duration,
        on_progress: P,
        on_event: C,
    ) where
        P: FnMut(f32, String),
        C: FnMut(SyncBatchEvent),
    {
        sync_batch_with_ops(
            self,
            removals,
            installs,
            updates,
            workshop_content_dir,
            uninstall_timeout,
            install_timeout,
            update_timeout,
            DEFAULT_POLL_INTERVAL,
            on_progress,
            on_event,
        );
    }

    /// Concurrent multi-mod uninstall using the shared sliding-window batch engine.
    pub fn uninstall_batch<P, C>(
        &self,
        items: &[(u64, String)],
        workshop_content_dir: &Path,
        per_item_timeout: Duration,
        on_progress: P,
        mut on_item_done: C,
    ) where
        P: FnMut(f32, String),
        C: FnMut(u64, Result<()>),
    {
        sync_batch_with_ops(
            self,
            items,
            &[],
            &[],
            workshop_content_dir,
            per_item_timeout,
            per_item_timeout,
            per_item_timeout,
            DEFAULT_POLL_INTERVAL,
            on_progress,
            |ev| {
                if let SyncBatchEvent::RemovalDone(wid, res) = ev {
                    on_item_done(wid, res);
                }
            },
        );
    }

    /// Has Steam download the newest version of already installed items in one
    /// batched queue and poll loop. Each item reports `Ok(true)` once Steam
    /// downloaded it, `Ok(false)` when Steam had nothing newer, or an error
    /// when it stalled for `per_item_timeout`.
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
        sync_batch_with_ops(
            self,
            &[],
            &[],
            items,
            Path::new(""),
            per_item_timeout,
            per_item_timeout,
            per_item_timeout,
            DEFAULT_POLL_INTERVAL,
            on_progress,
            |ev| {
                if let SyncBatchEvent::UpdateDone(wid, res) = ev {
                    on_item_done(wid, res);
                }
            },
        );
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

    fn observe(
        &mut self,
        state: u32,
        dl: Option<(u64, u64)>,
        now: Instant,
        timeout: Duration,
    ) -> UpdateVerdict {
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
            let since = *self.clean_since.get_or_insert(now);
            let settled = now.duration_since(since);
            if (self.saw_busy && settled >= UPDATE_SETTLE) || settled >= UPDATE_QUIET_GRACE {
                return UpdateVerdict::Done(self.saw_busy);
            }
        }
        if now.duration_since(self.last_progress_at) > timeout {
            return UpdateVerdict::Stalled;
        }
        let retrigger = !self.saw_busy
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
            "tick\n",
            "sub 7\n",
            "unsub 9\n",
            "subb 7 8\n",
            "unsubb 9\n",
            "dl 7\n",
            "dl 8\n",
            "dlb 7 8\n",
            "state 7\n",
            "info 7\n",
            "info 8\n",
            "poll 7 8\n",
            "calls 1007:s 1008:s 2009:u 99:s\n",
            "bogus\n",
            "sub x\n",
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
                Ok(String::new()),
                Ok("1007".into()),
                Ok("2009".into()),
                Ok("1007 1008".into()),
                Ok("2009".into()),
                Ok("1".into()),
                Ok("0".into()),
                Ok("10".into()),
                Ok("5".into()),
                Ok("40 100".into()),
                Ok("none".into()),
                Ok("5:40/100 0:-".into()),
                Ok("o p f20 n".into()),
                Err("unknown request `bogus`".into()),
                Err("`sub` needs a number".into()),
            ]
        );
        assert_eq!(
            *backend.log.borrow(),
            [
                "tick",
                "sub 7",
                "tick",
                "unsub 9",
                "tick",
                "sub 7",
                "sub 8",
                "tick",
                "unsub 9",
                "tick",
                "tick",
                "tick",
                "tick",
            ]
        );
    }

    struct MockConcurrentOps {
        workshop_dir: PathBuf,
        sub_batches: RefCell<Vec<Vec<u64>>>,
        unsub_batches: RefCell<Vec<Vec<u64>>>,
        dl_batches: RefCell<Vec<Vec<u64>>>,
        next_handle: RefCell<u64>,
        handle_to_wid: RefCell<HashMap<u64, u64>>,
        fail_first_sub_wid: Option<u64>,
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
                next_handle: RefCell::new(100),
                handle_to_wid: RefCell::new(HashMap::new()),
                fail_first_sub_wid: None,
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
            calls
                .iter()
                .map(|&(handle, kind)| {
                    if kind == ApiCallKind::Subscribe
                        && let Some(target) = self.fail_first_sub_wid
                        && self.handle_to_wid.borrow().get(&handle) == Some(&target)
                        && !*self.failed_once.borrow()
                    {
                        *self.failed_once.borrow_mut() = true;
                        return ApiCallStatus::Failed(20); // k_EResultBusy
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
            &removals,
            &installs,
            &[],
            &dir,
            Duration::from_secs(10),
            Duration::from_secs(10),
            Duration::from_secs(10),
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

        // All 4 removals and all 4 installs fit inside one MAX_IN_FLIGHT_RPC=12 window:
        // dispatched in ONE batch each on tick 0, never one-by-one!
        assert_eq!(ops.unsub_batches.borrow().len(), 1);
        assert_eq!(ops.unsub_batches.borrow()[0], vec![1, 2, 3, 4]);
        assert_eq!(ops.sub_batches.borrow().len(), 1);
        assert_eq!(ops.sub_batches.borrow()[0], vec![101, 102, 103, 104]);
        assert_eq!(ops.dl_batches.borrow().len(), 1);
        assert_eq!(ops.dl_batches.borrow()[0], vec![101, 102, 103, 104]);
        assert_eq!(removed.len(), 4);
        assert_eq!(installed.len(), 4);
        // All 8 completed in a single poll tick -> only 1 TickFlush instead of 8 disk rewrites!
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
            &removals,
            &installs,
            &[],
            &dir,
            Duration::from_secs(180),
            Duration::from_secs(180),
            Duration::from_secs(180),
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
            &[],
            &installs,
            &[],
            &dir,
            Duration::from_secs(10),
            Duration::from_secs(10),
            Duration::from_secs(10),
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
        // Fast A and Fast B finish immediately while 201 backs off and retries.
        assert_eq!(order.len(), 3);
        assert_eq!(order[2], 201, "throttled item retried after others finished");
        assert_eq!(ops.sub_batches.borrow().len(), 2);
        assert_eq!(ops.sub_batches.borrow()[0], vec![201, 202, 203]);
        assert_eq!(ops.sub_batches.borrow()[1], vec![201]);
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
}
