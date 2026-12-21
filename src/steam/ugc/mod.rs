use crate::app_meta::RIMWORLD_APP_ID;
use crate::model::progress::{BatchEstimate, BatchStats, Step};
use crate::platform::process::{hidden_command, own_exe};
use anyhow::Result;
use libloading::Library;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void};
use std::fmt;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Duration;

// Steam EItemState bitflags
pub const ITEM_STATE_SUBSCRIBED: u32 = 1;
pub const ITEM_STATE_INSTALLED: u32 = 4;
pub const ITEM_STATE_NEEDS_UPDATE: u32 = 8;
pub const ITEM_STATE_DOWNLOADING: u32 = 16;
pub const ITEM_STATE_DOWNLOAD_PENDING: u32 = 32;

/// Serializes Steamworks Init/Shutdown so two sessions can never overlap in one process.
pub(super) static STEAM_SESSION_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Loaded `libsteam_api.so` handles kept resident for the life of the process.
/// Avoiding `dlclose` prevents segfaults if Steamworks IPC threads linger after
/// `SteamAPI_Shutdown` or when a second Apply/Rollback opens a new session.
pub(super) static LOADED_LIBS: LazyLock<Mutex<HashMap<PathBuf, &'static Library>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

mod batch;
mod elf;
mod eval;
mod host;
mod progress;
mod protocol;
mod rpc;
mod update_watch;

use batch::sync_batch_with_ops;
pub use elf::discover_steam_ugc_symbol;
pub use protocol::{HOST_FLAG, run_host};
use protocol::{ApiCallKind, ApiCallStatus, HostLink, ItemPoll};
#[cfg(test)]
use batch::sync_batch_core;
#[cfg(test)]
use elf::parse_elf64_dynsym_for_ugc;
#[cfg(test)]
use progress::BatchScale;
#[cfg(test)]
use protocol::{UgcBackend, parse_reply, serve};
#[cfg(test)]
use update_watch::{UpdateVerdict, UpdateWatch};

#[cfg(test)]
mod tests;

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
pub(super) const CB_SUBSCRIBE_RESULT: c_int = 1313;
pub(super) const CB_UNSUBSCRIBE_RESULT: c_int = 1315;
pub(super) const ERESULT_OK: i32 = 1;

/// `RemoteStorageSubscribePublishedFileResult_t` /
/// `RemoteStorageUnsubscribePublishedFileResult_t` share the same layout.
/// Valve packs callbacks to 4 bytes on Linux/macOS and 8 bytes on Windows.
#[cfg(not(windows))]
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
pub(super) struct PublishedFileSubResult {
    pub(super) result: i32,
    pub(super) published_file_id: u64,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct PublishedFileSubResult {
    pub(super) result: i32,
    pub(super) published_file_id: u64,
}


#[cfg(not(windows))]
const _: () = assert!(std::mem::size_of::<PublishedFileSubResult>() == 12);
#[cfg(windows)]
const _: () = assert!(std::mem::size_of::<PublishedFileSubResult>() == 16);

/// Structured classification for Steamworks UGC errors so callers can
/// distinguish "Steam is not running / helper cannot start" from retryable
/// per-item download timeouts without fragile string matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UgcErrorKind {
    /// Steam client is not running, `SteamAPI_InitFlat` failed, library is
    /// missing, or the helper process could not be launched.
    SteamworksUnavailable,
    /// The helper child process exited or disconnected mid-session.
    HelperDisconnected,
    /// Per-item download/timeout/network failure worth retrying selectively.
    Transient,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UgcError {
    pub kind: UgcErrorKind,
    pub message: String,
}

impl UgcError {
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            kind: UgcErrorKind::SteamworksUnavailable,
            message: message.into(),
        }
    }

    pub fn helper_disconnected(message: impl Into<String>) -> Self {
        Self {
            kind: UgcErrorKind::HelperDisconnected,
            message: message.into(),
        }
    }

    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            kind: UgcErrorKind::Transient,
            message: message.into(),
        }
    }
}

impl fmt::Display for UgcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UgcError {}

/// Extracts [`UgcErrorKind`] from an [`anyhow::Error`] chain, defaulting to
/// [`UgcErrorKind::Transient`] for unclassified I/O or network failures.
pub fn classify_ugc_error(err: &anyhow::Error) -> UgcErrorKind {
    for cause in err.chain() {
        if let Some(ugc) = cause.downcast_ref::<UgcError>() {
            return ugc.kind;
        }
    }
    UgcErrorKind::Transient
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
            return Err(anyhow::Error::new(UgcError::unavailable(format!(
                "Steamworks library not found at {}",
                so_path.display()
            ))));
        }
        let session_guard = STEAM_SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let exe = own_exe()
            .map_err(|e| anyhow::Error::new(UgcError::unavailable(format!("{e:#}"))))?;
        let mut child = hidden_command(exe)
            .arg(HOST_FLAG)
            .arg(so_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| {
                anyhow::Error::new(UgcError::unavailable(format!(
                    "failed starting the Steamworks helper process: {e}"
                )))
            })?;
        let stdin = child.stdin.take();
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| anyhow::Error::new(UgcError::unavailable("helper has no stdout")))?,
        );
        let mut link = HostLink {
            child,
            stdin,
            stdout,
            broken: false,
        };
        if let Err(e) = link.read_reply() {
            link.finish();
            return Err(anyhow::Error::new(UgcError::unavailable(format!("{e:#}"))));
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
pub(super) const MAX_IN_FLIGHT_RPC: usize = 12;
/// Max IDs packed into one stdin command line (well under Linux's 4096-byte PIPE_BUF).
pub(super) const HELPER_BATCH_CHUNK: usize = 64;
/// Fallback dispatch chunk + pacing if `ISteamUtils` is unavailable.
pub(super) const FALLBACK_DISPATCH_CHUNK: usize = 4;
pub(super) const FALLBACK_DISPATCH_PACING: Duration = Duration::from_millis(250);
pub(super) const RPC_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(100);
pub(super) const CONFIRMED_UNSUB_SETTLE: Duration = Duration::from_millis(300);
pub(super) const FALLBACK_UNSUB_SETTLE: Duration = Duration::from_millis(1500);
pub const DEFAULT_UNINSTALL_TIMEOUT: Duration = Duration::from_secs(45);
pub const DEFAULT_INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
pub const DEFAULT_UPDATE_TIMEOUT: Duration = Duration::from_secs(120);
pub(super) const RETRIGGER_INTERVAL: Duration = Duration::from_secs(4);
pub(super) const INSTALL_RETRIGGER_INTERVAL: Duration = RETRIGGER_INTERVAL;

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
    /// Per-item costs that weight progress (big downloads count for more).
    pub estimate: BatchEstimate,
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
    pub fn sync_batch<P, C>(&self, spec: &SyncBatchSpec<'_>, on_progress: P, on_event: C) -> BatchStats
    where
        P: FnMut(Step, String),
        C: FnMut(SyncBatchEvent),
    {
        sync_batch_with_ops(self, spec, DEFAULT_POLL_INTERVAL, on_progress, on_event)
    }

    /// Has Steam download the newest version of already installed items in one
    /// batched queue and poll loop.
    pub fn update_batch<P, C>(
        &self,
        items: &[(u64, String)],
        per_item_timeout: Duration,
        estimate: BatchEstimate,
        on_progress: P,
        mut on_item_done: C,
    ) -> BatchStats
    where
        P: FnMut(Step, String),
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
            estimate,
        };
        sync_batch_with_ops(self, &spec, DEFAULT_POLL_INTERVAL, on_progress, |ev| {
            if let SyncBatchEvent::UpdateDone(wid, res) = ev {
                on_item_done(wid, res);
            }
        })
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

impl Drop for SteamUgcSession {
    fn drop(&mut self) {
        self.link.get_mut().finish();
    }
}

