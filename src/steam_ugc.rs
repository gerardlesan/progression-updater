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
type SubscribeFn = unsafe extern "C" fn(*mut c_void, u64) -> u64;
type UnsubscribeFn = unsafe extern "C" fn(*mut c_void, u64) -> u64;
// Use `u8` for C `bool` returns so any non-0/1 byte from FFI can never cause Rust UB.
type DownloadItemFn = unsafe extern "C" fn(*mut c_void, u64, u8) -> u8;
type GetItemStateFn = unsafe extern "C" fn(*mut c_void, u64) -> u32;
type GetItemDownloadInfoFn = unsafe extern "C" fn(*mut c_void, u64, *mut u64, *mut u64) -> u8;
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

/// The in-process Steamworks connection. It lives only inside the helper child
/// process (`run_host`): Steam counts whichever process calls `SteamAPI_InitFlat`
/// as RimWorld until that process exits, `SteamAPI_Shutdown` notwithstanding, so
/// hosting it in the app itself would block launching RimWorld after any Apply.
struct SteamworksHost {
    ugc_ptr: *mut c_void,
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

        shutdown_guard.disarm();
        Ok(Self {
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

    fn pump_callbacks(&self, total: Duration) {
        let end = Instant::now() + total;
        while Instant::now() < end {
            unsafe { (self.run_callbacks_fn)() };
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn tick_callbacks(&self) {
        unsafe { (self.run_callbacks_fn)() };
    }

    fn subscribe_sequential(&self, workshop_id: u64) {
        unsafe {
            (self.subscribe_fn)(self.ugc_ptr, workshop_id);
        }
        self.pump_callbacks(Duration::from_millis(1000));
    }

    fn unsubscribe_sequential(&self, workshop_id: u64) {
        unsafe {
            (self.unsubscribe_fn)(self.ugc_ptr, workshop_id);
        }
        self.pump_callbacks(Duration::from_millis(600));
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

/// The calls the app makes on a Steamworks session, as served by the helper.
trait UgcBackend {
    fn tick(&self);
    fn subscribe(&self, workshop_id: u64);
    fn unsubscribe(&self, workshop_id: u64);
    fn download(&self, workshop_id: u64) -> bool;
    fn state(&self, workshop_id: u64) -> u32;
    fn info(&self, workshop_id: u64) -> Option<(u64, u64)>;
}

impl UgcBackend for SteamworksHost {
    fn tick(&self) {
        self.tick_callbacks();
    }
    fn subscribe(&self, workshop_id: u64) {
        self.subscribe_sequential(workshop_id);
    }
    fn unsubscribe(&self, workshop_id: u64) {
        self.unsubscribe_sequential(workshop_id);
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

/// Answers one request line; `Err` carries the message for an `err` reply.
fn handle_request(backend: &impl UgcBackend, line: &str) -> std::result::Result<String, String> {
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or_default();
    let arg = parts.next().map(str::parse::<u64>);
    let num = || match arg.clone() {
        Some(Ok(n)) => Ok(n),
        _ => Err(format!("`{cmd}` needs a number")),
    };
    match cmd {
        "tick" => {
            backend.tick();
            Ok(String::new())
        }
        "sub" => {
            backend.subscribe(num()?);
            Ok(String::new())
        }
        "unsub" => {
            backend.unsubscribe(num()?);
            Ok(String::new())
        }
        "dl" => Ok(if backend.download(num()?) { "1" } else { "0" }.into()),
        "state" => Ok(backend.state(num()?).to_string()),
        "info" => Ok(match backend.info(num()?) {
            Some((done, total)) => format!("{done} {total}"),
            None => "none".into(),
        }),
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

    /// Sends one request; a dead helper makes every later call a no-op, so the
    /// batches below time out per item and report those items as failed.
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

    pub fn tick_callbacks(&self) {
        self.call("tick");
    }

    pub fn subscribe_sequential(&self, workshop_id: u64) {
        self.call(&format!("sub {workshop_id}"));
    }

    pub fn unsubscribe_sequential(&self, workshop_id: u64) {
        self.call(&format!("unsub {workshop_id}"));
    }

    pub fn trigger_download(&self, workshop_id: u64) -> bool {
        self.call(&format!("dl {workshop_id}")).as_deref() == Some("1")
    }

    pub fn item_state(&self, workshop_id: u64) -> u32 {
        self.call(&format!("state {workshop_id}"))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }

    pub fn download_info(&self, workshop_id: u64) -> Option<(u64, u64)> {
        let payload = self.call(&format!("info {workshop_id}"))?;
        let (done, total) = payload.split_once(' ')?;
        Some((done.parse().ok()?, total.parse().ok()?))
    }

    /// Pipelined multi-mod install: subscribes sequentially (~1s callback pump per mod so
    /// Steam never drops burst requests) and immediately triggers each download so Steam
    /// overlaps network transfers across the whole batch. Calls `on_item_done` as soon as
    /// each individual mod lands on disk so callers can commit checkpoints incrementally.
    pub fn install_batch<P, C>(
        &self,
        items: &[(u64, String)],
        workshop_content_dir: &Path,
        per_item_timeout: Duration,
        mut on_progress: P,
        mut on_item_done: C,
    ) where
        P: FnMut(f32, String),
        C: FnMut(u64, Result<()>),
    {
        struct PendingInstall {
            workshop_id: u64,
            title: String,
            queued_at: Instant,
            last_progress_at: Instant,
            last_trigger_at: Instant,
            last_bytes: u64,
            retried_subscribe: bool,
        }

        if items.is_empty() {
            return;
        }
        let total = items.len();
        let mut pending: Vec<PendingInstall> = Vec::with_capacity(total);
        let mut finished = 0usize;

        let poll_pending = |pending: &mut Vec<PendingInstall>,
                            finished: &mut usize,
                            on_item_done: &mut C|
         -> (f32, Option<String>) {
            self.tick_callbacks();
            let mut active_frac_sum = 0.0f32;
            let mut active_downloads = 0usize;
            let mut spotlight_dl: Option<(String, u64, u64)> = None;
            let mut first_installing: Option<String> = None;

            let mut idx = 0;
            while idx < pending.len() {
                let wid = pending[idx].workshop_id;
                let mod_dir = workshop_content_dir.join(wid.to_string());
                let state = self.item_state(wid);
                let dl = self.download_info(wid);

                let is_downloading =
                    (state & (ITEM_STATE_DOWNLOADING | ITEM_STATE_DOWNLOAD_PENDING)) != 0;
                let is_installed = (state & ITEM_STATE_INSTALLED) != 0
                    && (state & ITEM_STATE_NEEDS_UPDATE) == 0
                    && !is_downloading;

                if find_about_xml(&mod_dir).is_some() && !is_downloading {
                    let done_item = pending.remove(idx);
                    *finished += 1;
                    on_item_done(done_item.workshop_id, Ok(()));
                    continue;
                }

                if let Some((got, tot)) = dl {
                    if got > pending[idx].last_bytes {
                        pending[idx].last_bytes = got;
                        pending[idx].last_progress_at = Instant::now();
                    }
                    let frac = (got as f32 / tot.max(1) as f32).clamp(0.0, 0.99);
                    active_frac_sum += frac;
                    active_downloads += 1;
                    if spotlight_dl.is_none() {
                        spotlight_dl = Some((pending[idx].title.clone(), got, tot));
                    }
                } else if is_installed {
                    active_frac_sum += 0.95;
                    if first_installing.is_none() {
                        first_installing = Some(pending[idx].title.clone());
                    }
                } else if is_downloading {
                    active_frac_sum += 0.10;
                    active_downloads += 1;
                    if first_installing.is_none() {
                        first_installing = Some(pending[idx].title.clone());
                    }
                } else if first_installing.is_none() {
                    first_installing = Some(pending[idx].title.clone());
                }

                // Retry once if Steam's initial subscription-list sync dropped a subscribe.
                if !pending[idx].retried_subscribe
                    && pending[idx].queued_at.elapsed() > Duration::from_secs(10)
                    && (state & ITEM_STATE_SUBSCRIBED) == 0
                {
                    pending[idx].retried_subscribe = true;
                    self.subscribe_sequential(wid);
                    let _ = self.trigger_download(wid);
                    pending[idx].last_trigger_at = Instant::now();
                } else if pending[idx].queued_at.elapsed() > Duration::from_secs(4)
                    && !is_downloading
                    && (state & ITEM_STATE_INSTALLED) == 0
                    && pending[idx].last_trigger_at.elapsed() >= Duration::from_secs(4)
                {
                    let _ = self.trigger_download(wid);
                    pending[idx].last_trigger_at = Instant::now();
                }

                if pending[idx].last_progress_at.elapsed() > per_item_timeout {
                    let timed_out = pending.remove(idx);
                    *finished += 1;
                    on_item_done(
                        timed_out.workshop_id,
                        Err(anyhow!(
                            "timed out waiting for Steam to download Workshop item {} (state=0x{state:x})",
                            timed_out.workshop_id
                        )),
                    );
                    continue;
                }

                idx += 1;
            }

            let overall = ((*finished as f32 + active_frac_sum) / total as f32).clamp(0.0, 1.0);
            let done_plus = (*finished + 1).min(total);
            let label = if let Some((title, got, tot)) = spotlight_dl {
                let extra = if active_downloads > 1 {
                    format!(" (+{} active)", active_downloads - 1)
                } else {
                    String::new()
                };
                Some(format!(
                    "Downloading {done_plus}/{total}: {title} ({:.1}/{:.1} MB){extra}",
                    got as f64 / (1024.0 * 1024.0),
                    tot as f64 / (1024.0 * 1024.0)
                ))
            } else {
                first_installing.map(|title| {
                    let extra = if pending.len() > 1 {
                        format!(" (+{} queued)", pending.len() - 1)
                    } else {
                        String::new()
                    };
                    format!("Installing {done_plus}/{total}: {title}{extra}")
                })
            };

            (overall, label)
        };

        // Phase 1: subscribe sequentially while overlapping downloads of earlier items.
        for (idx, (wid, title)) in items.iter().enumerate() {
            let sub_frac =
                ((finished as f32 + (idx as f32) * 0.15) / total as f32).clamp(0.0, 0.95);
            on_progress(
                sub_frac,
                format!("Subscribing {}/{}: {}", idx + 1, total, title),
            );
            self.subscribe_sequential(*wid);
            let _ = self.trigger_download(*wid);
            let now = Instant::now();
            pending.push(PendingInstall {
                workshop_id: *wid,
                title: title.clone(),
                queued_at: now,
                last_progress_at: now,
                last_trigger_at: now,
                last_bytes: 0,
                retried_subscribe: false,
            });
            // Opportunistically commit any earlier item that already finished downloading.
            let (overall, maybe_label) = poll_pending(&mut pending, &mut finished, &mut on_item_done);
            if let Some(lbl) = maybe_label {
                on_progress(overall, lbl);
            }
        }

        // Phase 2: poll all remaining downloads concurrently until every item finishes or times out.
        while !pending.is_empty() {
            let (overall, maybe_label) = poll_pending(&mut pending, &mut finished, &mut on_item_done);
            if let Some(lbl) = maybe_label {
                on_progress(overall, lbl);
            }
            if !pending.is_empty() {
                thread::sleep(Duration::from_millis(150));
            }
        }
    }

    /// Pipelined multi-mod uninstall: unsubscribes sequentially (600ms callback pump each)
    /// and settles all items concurrently once `!still_subscribed` holds steady for 1.5s.
    pub fn uninstall_batch<P, C>(
        &self,
        items: &[(u64, String)],
        workshop_content_dir: &Path,
        per_item_timeout: Duration,
        mut on_progress: P,
        mut on_item_done: C,
    ) where
        P: FnMut(f32, String),
        C: FnMut(u64, Result<()>),
    {
        struct PendingUninstall {
            workshop_id: u64,
            title: String,
            started_at: Instant,
            unsubscribed_since: Option<Instant>,
            retried: bool,
        }

        if items.is_empty() {
            return;
        }
        let total = items.len();
        let mut pending: Vec<PendingUninstall> = Vec::with_capacity(total);
        let mut finished = 0usize;

        let poll_pending = |pending: &mut Vec<PendingUninstall>,
                            finished: &mut usize,
                            on_item_done: &mut C| {
            self.tick_callbacks();
            let mut idx = 0;
            while idx < pending.len() {
                let wid = pending[idx].workshop_id;
                let mod_dir = workshop_content_dir.join(wid.to_string());
                let state = self.item_state(wid);
                let still_subscribed = (state & ITEM_STATE_SUBSCRIBED) != 0;

                if !still_subscribed {
                    let ready = !mod_dir.exists()
                        || pending[idx]
                            .unsubscribed_since
                            .get_or_insert_with(Instant::now)
                            .elapsed()
                            >= Duration::from_millis(1500);
                    if ready {
                        let done_item = pending.remove(idx);
                        *finished += 1;
                        on_item_done(done_item.workshop_id, Ok(()));
                        continue;
                    }
                } else {
                    pending[idx].unsubscribed_since = None;
                }

                if !pending[idx].retried
                    && pending[idx].started_at.elapsed() > Duration::from_secs(4)
                    && still_subscribed
                {
                    pending[idx].retried = true;
                    self.unsubscribe_sequential(wid);
                }

                if pending[idx].started_at.elapsed() > per_item_timeout {
                    let done_item = pending.remove(idx);
                    *finished += 1;
                    if !still_subscribed {
                        on_item_done(done_item.workshop_id, Ok(()));
                    } else {
                        on_item_done(
                            done_item.workshop_id,
                            Err(anyhow!(
                                "timed out waiting for Steam to unsubscribe Workshop item {} (state=0x{state:x})",
                                done_item.workshop_id
                            )),
                        );
                    }
                    continue;
                }

                idx += 1;
            }
        };

        // Phase 1: unsubscribe sequentially while letting earlier items settle concurrently.
        for (idx, (wid, title)) in items.iter().enumerate() {
            on_progress(
                ((finished as f32 + idx as f32 * 0.4) / total as f32).clamp(0.0, 0.95),
                format!("Removing {}/{}: {}", idx + 1, total, title),
            );
            self.unsubscribe_sequential(*wid);
            pending.push(PendingUninstall {
                workshop_id: *wid,
                title: title.clone(),
                started_at: Instant::now(),
                unsubscribed_since: None,
                retried: false,
            });
            poll_pending(&mut pending, &mut finished, &mut on_item_done);
        }

        // Phase 2: finish settling remaining items together.
        while !pending.is_empty() {
            poll_pending(&mut pending, &mut finished, &mut on_item_done);
            if let Some(first) = pending.first() {
                let done_plus = (finished + 1).min(total);
                on_progress(
                    (finished as f32 / total as f32).clamp(0.0, 0.99),
                    format!("Finishing removal {done_plus}/{total}: {}", first.title),
                );
                thread::sleep(Duration::from_millis(150));
            }
        }
    }

    /// Has Steam download the newest version of already installed items. All
    /// downloads are queued up front so Steam overlaps them; each item reports
    /// `Ok(true)` once Steam downloaded it, `Ok(false)` when Steam had nothing
    /// newer, or an error when it stalled for `per_item_timeout`.
    pub fn update_batch<P, C>(
        &self,
        items: &[(u64, String)],
        per_item_timeout: Duration,
        mut on_progress: P,
        mut on_item_done: C,
    ) where
        P: FnMut(f32, String),
        C: FnMut(u64, Result<bool>),
    {
        if items.is_empty() {
            return;
        }
        let total = items.len();
        let mut pending: Vec<(u64, &str, UpdateWatch)> = Vec::with_capacity(total);
        for (idx, (wid, title)) in items.iter().enumerate() {
            on_progress(
                (idx as f32 / total as f32 * 0.05).clamp(0.0, 0.05),
                format!("Queueing update {}/{total}: {title}", idx + 1),
            );
            let _ = self.trigger_download(*wid);
            self.tick_callbacks();
            pending.push((*wid, title.as_str(), UpdateWatch::new(Instant::now())));
        }

        let mut finished = 0usize;
        while !pending.is_empty() {
            self.tick_callbacks();
            let now = Instant::now();
            let mut active_sum = 0.0f32;
            let mut spotlight: Option<(String, u64, u64)> = None;
            let mut idx = 0;
            while idx < pending.len() {
                let (wid, title, watch) = &mut pending[idx];
                let state = self.item_state(*wid);
                let dl = self.download_info(*wid);
                match watch.observe(state, dl, now, per_item_timeout) {
                    UpdateVerdict::Waiting { retrigger } => {
                        if retrigger {
                            let _ = self.trigger_download(*wid);
                        }
                        active_sum += watch.fraction;
                        if spotlight.is_none()
                            && let Some((got, tot)) = dl
                        {
                            spotlight = Some((title.to_string(), got, tot));
                        }
                        idx += 1;
                    }
                    UpdateVerdict::Done(downloaded) => {
                        let wid = *wid;
                        pending.remove(idx);
                        finished += 1;
                        on_item_done(wid, Ok(downloaded));
                    }
                    UpdateVerdict::Stalled => {
                        let wid = *wid;
                        pending.remove(idx);
                        finished += 1;
                        on_item_done(
                            wid,
                            Err(anyhow!(
                                "Steam did not download Workshop item {wid} (state=0x{state:x})"
                            )),
                        );
                    }
                }
            }
            let overall = 0.05 + 0.95 * ((finished as f32 + active_sum) / total as f32);
            let done_plus = (finished + 1).min(total);
            let label = match (spotlight, pending.first()) {
                (Some((title, got, tot)), _) => format!(
                    "Updating {done_plus}/{total}: {title} ({:.1}/{:.1} MB)",
                    got as f64 / (1024.0 * 1024.0),
                    tot as f64 / (1024.0 * 1024.0)
                ),
                (None, Some((_, title, _))) => format!("Updating {done_plus}/{total}: {title}"),
                (None, None) => format!("Updated {total}/{total}"),
            };
            on_progress(overall.clamp(0.0, 1.0), label);
            if !pending.is_empty() {
                thread::sleep(Duration::from_millis(300));
            }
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

    struct FakeBackend {
        log: RefCell<Vec<String>>,
    }

    impl UgcBackend for FakeBackend {
        fn tick(&self) {
            self.log.borrow_mut().push("tick".into());
        }
        fn subscribe(&self, id: u64) {
            self.log.borrow_mut().push(format!("sub {id}"));
        }
        fn unsubscribe(&self, id: u64) {
            self.log.borrow_mut().push(format!("unsub {id}"));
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
    fn helper_protocol_round_trips_every_request() {
        let backend = FakeBackend { log: RefCell::new(Vec::new()) };
        let input = "tick\nsub 7\nunsub 9\ndl 7\ndl 8\nstate 7\ninfo 7\ninfo 8\nbogus\nsub x\n";
        let mut out = Vec::new();
        serve(&backend, input.as_bytes(), &mut out).unwrap();
        // libsteam_api chatter may share the pipe, even glued to the front of a reply.
        let out = format!("Setting breakpad minidump AppID = 294100\nSteamInternal_{}", String::from_utf8(out).unwrap());
        let replies: Vec<_> = out.lines().filter_map(parse_reply).collect();
        assert_eq!(
            replies,
            vec![
                Ok(String::new()),
                Ok(String::new()),
                Ok(String::new()),
                Ok("1".into()),
                Ok("0".into()),
                Ok("5".into()),
                Ok("40 100".into()),
                Ok("none".into()),
                Err("unknown request `bogus`".into()),
                Err("`sub` needs a number".into()),
            ]
        );
        assert_eq!(*backend.log.borrow(), ["tick", "sub 7", "unsub 9"]);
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
