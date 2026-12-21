//! Crash-safe atomic file writes and orphan `.tmp` cleanup.
//!
//! Every persistent write goes through a unique sibling temporary file
//! (`.<name>.<pid>.<seq>.tmp`), optionally `fsync`s the file for user-critical
//! state, and replaces the target with an atomic `rename(2)`. If the process
//! is forcibly killed (`SIGKILL`) mid-write, the existing target file remains
//! intact and the orphaned temp file is swept on the next startup.

use anyhow::{Context, Result};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `bytes` to `path` using a unique sibling temporary file.
/// When `durable` is true, calls `sync_all()` on the temporary file before renaming.
pub fn atomic_write(path: &Path, bytes: &[u8], durable: bool) -> Result<()> {
    atomic_write_with(path, durable, |file| {
        file.write_all(bytes)
            .with_context(|| format!("failed writing temp file for {}", path.display()))
    })
}

/// Streams content produced by `write_fn` into a unique sibling temporary file,
/// optionally `sync_all()`s it, and atomically renames it into `path`.
pub fn atomic_write_with<F>(path: &Path, durable: bool, write_fn: F) -> Result<()>
where
    F: FnOnce(&mut File) -> Result<()>,
{
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = unique_tmp_path(path);
    let write_res = (|| -> Result<()> {
        let mut file = File::create(&tmp_path)
            .with_context(|| format!("failed creating temp file {}", tmp_path.display()))?;
        write_fn(&mut file)?;
        file.flush()
            .with_context(|| format!("failed flushing temp file {}", tmp_path.display()))?;
        if durable {
            file.sync_all()
                .with_context(|| format!("failed syncing temp file {}", tmp_path.display()))?;
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err)
            .with_context(|| format!("failed renaming temp file into {}", path.display()));
    }

    Ok(())
}

fn unique_tmp_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".{name}.{pid}.{seq}.tmp"))
}

/// Removes leftover `*.tmp` files in `dir` from prior crashed/killed runs.
/// Active `.tmp` files owned by the current process PID are never touched.
pub fn sweep_orphaned_tmps(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let my_pid = std::process::id();
    let mut removed = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".tmp") {
            continue;
        }
        if is_owned_by_pid(name, my_pid) {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }

    removed
}

/// Checks whether a temp filename of the form `.<name>.<pid>.<seq>.tmp` belongs to `pid`.
fn is_owned_by_pid(file_name: &str, pid: u32) -> bool {
    let Some(without_ext) = file_name.strip_suffix(".tmp") else {
        return false;
    };
    let mut parts = without_ext.rsplitn(3, '.');
    let Some(_seq) = parts.next() else {
        return false;
    };
    let Some(pid_part) = parts.next() else {
        return false;
    };
    pid_part.parse::<u32>().ok() == Some(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn atomic_write_replaces_target_cleanly_without_leaving_tmps() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("state.json");

        atomic_write(&target, b"{\"v\":1}", true).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":1}");

        atomic_write(&target, b"{\"v\":2}", true).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":2}");

        let leftovers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn sweep_deletes_other_pid_and_legacy_tmps_but_keeps_current_pid() {
        let tmp = tempdir().unwrap();
        let my_pid = std::process::id();
        let dead_pid = my_pid.wrapping_add(999_999);

        let mine = tmp.path().join(format!(".metadata.json.{my_pid}.42.tmp"));
        let crashed = tmp.path().join(format!(".metadata.json.{dead_pid}.7.tmp"));
        let legacy = tmp.path().join("metadata.json.tmp");
        let real = tmp.path().join("metadata.json");

        for p in [&mine, &crashed, &legacy, &real] {
            fs::write(p, b"data").unwrap();
        }

        let removed = sweep_orphaned_tmps(tmp.path());
        assert_eq!(removed, 2);
        assert!(mine.exists(), "must not delete active current-PID tmp");
        assert!(real.exists(), "must not delete real files");
        assert!(!crashed.exists());
        assert!(!legacy.exists());
    }

    #[test]
    fn atomic_write_with_streams_and_rolls_back_on_error() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("cache.json");

        atomic_write_with(&target, true, |w| {
            w.write_all(b"{\"ok\":true}")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"ok\":true}");

        let err = atomic_write_with(&target, true, |w| {
            w.write_all(b"partial")?;
            anyhow::bail!("boom");
        });
        assert!(err.is_err());
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "{\"ok\":true}",
            "failed streaming write must preserve previous file"
        );
        let leftovers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "failed write must clean up temp file");
    }
}
