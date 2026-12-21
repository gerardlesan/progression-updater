//! Compressed thumbnail pipeline and bounded LRU GPU image cache for the
//! Mod Discovery carousel and the preview pane banner.
//!
//! Raw RimWorld `Preview.png` files can be 1080p (~8 MB as a GPU texture).
//! Carousel cards use a `480×270` cover-fit JPEG (~25 KB on disk, ~500 KB as a
//! texture) loaded through a bounded LRU [`crate::ui::widgets::LruImageCache`];
//! the preview banner uses a copy fitted inside `768×432`, prioritized ahead of
//! carousel preloads so hovering mods never waits behind background prefetches.

use crate::ui::app::WorkerEvent;
use crate::util::atomic_fs::{atomic_write_with, sweep_orphaned_tmps};
use async_channel::Sender;
use gpui_kit::*;
use image::ImageReader;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use std::collections::VecDeque;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::UNIX_EPOCH;

pub const CAROUSEL_THUMB_W: u32 = 480;
pub const CAROUSEL_THUMB_H: u32 = 270;
pub const BANNER_MAX_W: u32 = 768;
pub const BANNER_MAX_H: u32 = 432;
const JPEG_QUALITY: u8 = 86;
const MAX_CACHED_GPU_THUMBS: usize = 96;
const THUMB_WORKER_THREADS: usize = 2;
const MAX_QUEUED_CAROUSEL_JOBS: usize = 256;
const MAX_QUEUED_BANNER_JOBS: usize = 16;

/// What a generated thumbnail is for, routed back with the result.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ThumbTarget {
    /// A carousel card, keyed by preview key.
    Carousel(String),
    /// A preview pane banner, keyed by its source image path.
    Banner(PathBuf),
}

pub(crate) struct ThumbJob {
    pub target: ThumbTarget,
    pub source_path: PathBuf,
    pub cache_dir: PathBuf,
}

#[derive(Default)]
struct PriorityQueues {
    banners: VecDeque<ThumbJob>,
    carousel: VecDeque<ThumbJob>,
}

/// Two-lane priority queue feeding the background thumbnail workers:
/// interactive banner requests always drain ahead of carousel prefetches.
#[derive(Clone)]
pub(crate) struct ThumbQueue {
    inner: Arc<(Mutex<PriorityQueues>, Condvar)>,
    shutdown: Arc<AtomicBool>,
}

impl ThumbQueue {
    /// Enqueues a banner job onto the bounded LIFO lane (newest hover decodes first).
    /// Promotes duplicates to the back and returns `(queued, evicted_source_path)`
    /// so the caller can clear any evicted `Pending` cache entry.
    pub(crate) fn enqueue_banner(&self, job: ThumbJob) -> (bool, Option<PathBuf>) {
        if self.shutdown.load(Ordering::Relaxed) {
            return (false, None);
        }
        let (lock, cv) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        let src = job.source_path.clone();
        if let Some(pos) = q
            .banners
            .iter()
            .position(|j| matches!(&j.target, ThumbTarget::Banner(existing) if existing == &src))
        {
            if let Some(existing_job) = q.banners.remove(pos) {
                q.banners.push_back(existing_job);
            }
            cv.notify_one();
            return (true, None);
        }
        let evicted = if q.banners.len() >= MAX_QUEUED_BANNER_JOBS {
            q.banners.pop_front().map(|dropped| dropped.source_path)
        } else {
            None
        };
        q.banners.push_back(job);
        cv.notify_one();
        (true, evicted)
    }

    pub(crate) fn enqueue(&self, job: ThumbJob) -> bool {
        if self.shutdown.load(Ordering::Relaxed) {
            return false;
        }
        let (lock, cv) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        match &job.target {
            ThumbTarget::Banner(_) => {
                drop(q);
                return self.enqueue_banner(job).0;
            }
            ThumbTarget::Carousel(_) => {
                if q.carousel.len() >= MAX_QUEUED_CAROUSEL_JOBS {
                    return false;
                }
                q.carousel.push_back(job);
            }
        }
        cv.notify_one();
        true
    }
}

/// Spawns a tiny bounded background pool that generates compressed thumbnails
/// into `cache_dir` and notifies the UI thread, always prioritizing preview
/// banners ahead of carousel prefetches.
pub(crate) fn spawn_thumb_pool(
    event_tx: Sender<WorkerEvent>,
    shutdown: Arc<AtomicBool>,
) -> ThumbQueue {
    let inner = Arc::new((Mutex::new(PriorityQueues::default()), Condvar::new()));
    let queue = ThumbQueue {
        inner: Arc::clone(&inner),
        shutdown: Arc::clone(&shutdown),
    };
    for _ in 0..THUMB_WORKER_THREADS {
        let inner = Arc::clone(&inner);
        let event_tx = event_tx.clone();
        let shutdown = Arc::clone(&shutdown);
        thread::spawn(move || {
            let (lock, cv) = &*inner;
            loop {
                let job = {
                    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if shutdown.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Some(j) = q.banners.pop_back().or_else(|| q.carousel.pop_front()) {
                            break j;
                        }
                        let (guard, _) = cv
                            .wait_timeout(q, std::time::Duration::from_millis(250))
                            .unwrap_or_else(|e| e.into_inner());
                        q = guard;
                    }
                };
                let out = match &job.target {
                    ThumbTarget::Carousel(_) => {
                        ensure_compressed_thumb(&job.source_path, &job.cache_dir)
                    }
                    ThumbTarget::Banner(_) => ensure_banner_thumb(&job.source_path, &job.cache_dir),
                };
                let _ = event_tx.send_blocking(WorkerEvent::ThumbReady {
                    target: job.target,
                    path: out,
                });
            }
        });
    }
    queue
}

/// Cache file name for `source_path` at a given size mode, changing whenever
/// the source changes on disk.
fn cache_name(source_path: &Path, mode: &str, w: u32, h: u32) -> Option<String> {
    let meta = fs::metadata(source_path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut hasher = DefaultHasher::new();
    source_path.to_string_lossy().hash(&mut hasher);
    meta.len().hash(&mut hasher);
    mtime.hash(&mut hasher);
    mode.hash(&mut hasher);
    w.hash(&mut hasher);
    h.hash(&mut hasher);
    Some(format!("{:016x}.jpg", hasher.finish()))
}

fn decode(source_path: &Path) -> Option<image::DynamicImage> {
    // Many RimWorld mods save JPEG/WebP bytes with a `.png` extension, so sniff
    // the magic bytes rather than trusting the filename extension.
    ImageReader::open(source_path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()
}

fn write_jpeg(dest: &Path, img: &image::RgbImage) -> Option<PathBuf> {
    if let Some(dir) = dest.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let res = atomic_write_with(dest, false, |file| {
        let mut writer = BufWriter::new(file);
        let mut enc = JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY);
        enc.encode_image(img)?;
        Ok(())
    });
    if res.is_err() && !dest.is_file() {
        return None;
    }
    Some(dest.to_path_buf())
}

/// Returns the cached `480×270` cover-fit JPEG for `source_path`, generating it
/// if missing or if the source image changed on disk.
pub fn ensure_compressed_thumb(source_path: &Path, cache_dir: &Path) -> Option<PathBuf> {
    let name = cache_name(source_path, "fill", CAROUSEL_THUMB_W, CAROUSEL_THUMB_H)?;
    let dest = cache_dir.join(name);
    if dest.is_file() {
        return Some(dest);
    }
    let resized = decode(source_path)?
        .resize_to_fill(CAROUSEL_THUMB_W, CAROUSEL_THUMB_H, FilterType::Triangle)
        .to_rgb8();
    write_jpeg(&dest, &resized)
}

/// Returns a copy of `source_path` fitted inside `768×432` (aspect kept) for
/// the preview banner, or the source itself when it is already that small.
pub fn ensure_banner_thumb(source_path: &Path, cache_dir: &Path) -> Option<PathBuf> {
    if let Ok((w, h)) = image::image_dimensions(source_path)
        && w <= BANNER_MAX_W
        && h <= BANNER_MAX_H
    {
        return Some(source_path.to_path_buf());
    }
    let name = cache_name(source_path, "fit", BANNER_MAX_W, BANNER_MAX_H)?;
    let dest = cache_dir.join(name);
    if dest.is_file() {
        return Some(dest);
    }
    let img = decode(source_path)?;
    if img.width() <= BANNER_MAX_W && img.height() <= BANNER_MAX_H {
        return Some(source_path.to_path_buf());
    }
    let resized = img
        .resize(BANNER_MAX_W, BANNER_MAX_H, FilterType::Triangle)
        .to_rgb8();
    write_jpeg(&dest, &resized)
}

/// Prunes an on-disk thumbnail directory to keep at most `max_files` newest
/// entries (and sweeps orphaned `.tmp` files from crashed runs without touching
/// active temp files owned by this process).
pub fn prune_thumb_cache(cache_dir: &Path, max_files: usize) -> usize {
    let mut removed = sweep_orphaned_tmps(cache_dir);
    let Ok(rd) = fs::read_dir(cache_dir) else {
        return removed;
    };
    let mut entries: Vec<(u64, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("tmp") {
            continue;
        }
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push((mtime, path));
    }
    if entries.len() <= max_files {
        return removed;
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.0));
    for (_, old_path) in entries.into_iter().skip(max_files) {
        if fs::remove_file(&old_path).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub(crate) use crate::ui::widgets::{LruImageCache as DiscoveryImageCache, path_cache_key};

pub(crate) fn new_discovery_image_cache(cx: &mut App) -> Entity<DiscoveryImageCache> {
    DiscoveryImageCache::new(MAX_CACHED_GPU_THUMBS, cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use tempfile::tempdir;

    #[::core::prelude::v1::test]
    fn compresses_large_png_to_card_and_banner_sizes() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("Preview.png");
        let cache = tmp.path().join("carousel_thumbs");

        // Create a 1280×720 PNG source image.
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(1280, 720, |x, y| {
            Rgba([(x % 255) as u8, (y % 255) as u8, 128, 255])
        });
        img.save(&src).unwrap();

        let out = ensure_compressed_thumb(&src, &cache).expect("compressed thumb created");
        assert!(out.is_file());
        assert_eq!(out.extension().and_then(|e| e.to_str()), Some("jpg"));

        let decoded = image::open(&out).unwrap();
        assert_eq!(decoded.width(), CAROUSEL_THUMB_W);
        assert_eq!(decoded.height(), CAROUSEL_THUMB_H);

        // Second call hits cache directly.
        let out2 = ensure_compressed_thumb(&src, &cache).unwrap();
        assert_eq!(out, out2);

        let banner = ensure_banner_thumb(&src, &cache).expect("banner created");
        let decoded = image::open(&banner).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (BANNER_MAX_W, BANNER_MAX_H));

        // Small sources are used as they are.
        let small = tmp.path().join("small.png");
        image::RgbImage::new(300, 200).save(&small).unwrap();
        assert_eq!(ensure_banner_thumb(&small, &cache), Some(small));
    }

    #[::core::prelude::v1::test]
    fn banner_queue_is_lifo_capped_and_promotes_duplicates() {
        let queue = ThumbQueue {
            inner: Arc::new((Mutex::new(PriorityQueues::default()), Condvar::new())),
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let make_job = |i: usize| ThumbJob {
            target: ThumbTarget::Banner(PathBuf::from(format!("/tmp/b_{i}.png"))),
            source_path: PathBuf::from(format!("/tmp/b_{i}.png")),
            cache_dir: PathBuf::from("/tmp/cache"),
        };

        for i in 0..MAX_QUEUED_BANNER_JOBS {
            assert_eq!(queue.enqueue_banner(make_job(i)), (true, None));
        }
        // Promote b_0 to newest (back of LIFO queue) so b_1 becomes oldest.
        assert_eq!(queue.enqueue_banner(make_job(0)), (true, None));

        // Enqueuing one more evicts oldest (b_1) and returns its path.
        let (queued, evicted) = queue.enqueue_banner(make_job(99));
        assert!(queued);
        assert_eq!(evicted, Some(PathBuf::from("/tmp/b_1.png")));

        // Popping LIFO returns newest (b_99), then promoted (b_0).
        let (lock, _) = &*queue.inner;
        let mut q = lock.lock().unwrap();
        assert_eq!(q.banners.len(), MAX_QUEUED_BANNER_JOBS);
        assert_eq!(q.banners.pop_back().unwrap().source_path, PathBuf::from("/tmp/b_99.png"));
        assert_eq!(q.banners.pop_back().unwrap().source_path, PathBuf::from("/tmp/b_0.png"));
    }
}
