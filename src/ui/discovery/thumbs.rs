//! Compressed thumbnail pipeline and bounded LRU GPU image cache for the
//! Mod Discovery carousel and the preview pane banner.
//!
//! Raw RimWorld `Preview.png` files can be 1080p (~8 MB as a GPU texture).
//! Carousel cards use a `480×270` cover-fit JPEG (~25 KB on disk, ~500 KB as a
//! texture) loaded through a bounded LRU [`DiscoveryImageCache`]; the preview
//! banner uses a copy fitted inside `768×432`, so hovering mods never uploads
//! full-size textures on the UI thread.

use crate::atomic_fs::{atomic_write_with, sweep_orphaned_tmps};
use crate::ui::app::WorkerEvent;
use async_channel::Sender;
use gpui_kit::*;
use image::ImageReader;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use std::collections::HashMap;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::UNIX_EPOCH;

pub const CAROUSEL_THUMB_W: u32 = 480;
pub const CAROUSEL_THUMB_H: u32 = 270;
pub const BANNER_MAX_W: u32 = 768;
pub const BANNER_MAX_H: u32 = 432;
const JPEG_QUALITY: u8 = 86;
const MAX_CACHED_GPU_THUMBS: usize = 96;
const THUMB_WORKER_THREADS: usize = 2;

/// What a generated thumbnail is for, routed back with the result.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ThumbTarget {
    /// A carousel card, keyed by preview key.
    Carousel(String),
    /// A preview pane banner, keyed by its source image path.
    Banner(PathBuf),
}

pub(crate) struct CarouselThumbJob {
    pub target: ThumbTarget,
    pub source_path: PathBuf,
    pub cache_dir: PathBuf,
}

/// Spawns a tiny bounded background pool that generates compressed thumbnails
/// into `cache_dir` and notifies the UI thread.
pub(crate) fn spawn_carousel_thumb_pool(
    event_tx: Sender<WorkerEvent>,
    shutdown: Arc<AtomicBool>,
) -> Sender<CarouselThumbJob> {
    let (tx, rx) = async_channel::unbounded::<CarouselThumbJob>();
    for _ in 0..THUMB_WORKER_THREADS {
        let rx = rx.clone();
        let event_tx = event_tx.clone();
        let shutdown = shutdown.clone();
        thread::spawn(move || {
            while let Ok(job) = rx.recv_blocking() {
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }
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
    tx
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

/// Prunes the on-disk `carousel_thumbs/` cache to keep at most `max_files` newest
/// entries (and sweeps orphaned `.tmp` files from crashed runs without touching
/// active temp files owned by this process).
pub fn prune_carousel_thumb_cache(cache_dir: &Path, max_files: usize) -> usize {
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
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_path) in entries.into_iter().skip(max_files) {
        if fs::remove_file(&old_path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Precomputes the cache key for a thumbnail path so the hot paint loop does
/// not hash path bytes on every frame.
pub(crate) fn path_cache_key(path: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

struct CachedThumb {
    item: ImageCacheItem,
    last_used: u64,
}

/// Bounded LRU `ImageCache` dedicated to carousel thumbnails so scrolling through
/// hundreds of mods never leaks decoded GPU textures.
pub(crate) struct DiscoveryImageCache {
    entries: HashMap<u64, CachedThumb>,
    clock: u64,
}

impl DiscoveryImageCache {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            entries: HashMap::with_capacity(MAX_CACHED_GPU_THUMBS + 1),
            clock: 0,
        });
        cx.observe_release(&entity, |cache, cx| {
            for (_, entry) in cache.entries.drain() {
                if let Some(Ok(image)) = entry.item.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        entity
    }

    /// Hot-path lookup using a precomputed [`path_cache_key`], avoiding path
    /// hashing and `Resource` construction on cache hits.
    pub(crate) fn load_path(
        &mut self,
        key: u64,
        path: &Arc<Path>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;

        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = tick;
            return entry.item.use_image(window);
        }

        self.evict_if_full(window, cx);

        let resource = Resource::Path(path.clone());
        let item = ImageCacheItem::new(&resource, cx);
        let result = item.use_image(window);
        self.entries.insert(
            key,
            CachedThumb {
                item,
                last_used: tick,
            },
        );
        result
    }

    fn evict_if_full(&mut self, window: &mut Window, cx: &mut App) {
        while self.entries.len() >= MAX_CACHED_GPU_THUMBS {
            let Some(&oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k)
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key)
                && let Some(Ok(image)) = evicted.item.get()
            {
                cx.drop_image(image, Some(window));
            }
        }
    }
}

impl ImageCache for DiscoveryImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = match resource {
            Resource::Path(p) => path_cache_key(p),
            _ => {
                let mut hasher = DefaultHasher::new();
                resource.hash(&mut hasher);
                hasher.finish()
            }
        };

        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;

        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = tick;
            return entry.item.use_image(window);
        }

        self.evict_if_full(window, cx);

        let item = ImageCacheItem::new(resource, cx);
        let result = item.use_image(window);
        self.entries.insert(
            key,
            CachedThumb {
                item,
                last_used: tick,
            },
        );
        result
    }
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
}
