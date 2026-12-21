use super::host::SteamworksHost;
use anyhow::{Context, Result, bail};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout};
use std::thread;
use std::time::{Duration, Instant};

/// Argument that turns the app binary into the Steamworks helper (`run_host`).
pub const HOST_FLAG: &str = "--steamworks-host";

/// Marks protocol lines on the helper's stdout. `libsteam_api` prints its own
/// chatter there too, possibly mid-line, so replies are found by this marker.
const REPLY_MARKER: &str = "@pu ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ApiCallKind {
    Subscribe,
    Unsubscribe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ApiCallStatus {
    Pending,
    Ok,
    Failed(i32),
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct ItemPoll {
    pub(super) state: u32,
    pub(super) download: Option<(u64, u64)>,
}

/// The calls the app makes on a Steamworks session, as served by the helper.
pub(super) trait UgcBackend {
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
pub(super) fn handle_request(backend: &impl UgcBackend, line: &str) -> std::result::Result<String, String> {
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
pub(super) fn serve(backend: &impl UgcBackend, input: impl BufRead, mut out: impl Write) -> io::Result<()> {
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
pub(super) fn parse_reply(line: &str) -> Option<std::result::Result<String, String>> {
    let reply = &line[line.find(REPLY_MARKER)? + REPLY_MARKER.len()..];
    let reply = reply.trim_end();
    if let Some(payload) = reply.strip_prefix("ok") {
        Some(Ok(payload.trim_start().to_string()))
    } else {
        Some(Err(reply.strip_prefix("err").unwrap_or(reply).trim().to_string()))
    }
}

pub(super) struct HostLink {
    pub(super) child: Child,
    pub(super) stdin: Option<ChildStdin>,
    pub(super) stdout: BufReader<ChildStdout>,
    pub(super) broken: bool,
}

impl HostLink {
    pub(super) fn read_reply(&mut self) -> Result<String> {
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

    pub(super) fn request(&mut self, cmd: &str) -> Result<String> {
        let stdin = self.stdin.as_mut().context("Steamworks helper is closed")?;
        stdin.write_all(format!("{cmd}\n").as_bytes())?;
        stdin.flush()?;
        self.read_reply()
    }

    /// Closes stdin so the helper shuts Steamworks down, then reaps it.
    pub(super) fn finish(&mut self) {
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

