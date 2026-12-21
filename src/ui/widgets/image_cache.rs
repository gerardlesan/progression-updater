//! Bounded LRU `ImageCache` shared by the preview banner and Discovery carousel.

use gpui_kit::*;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

struct CachedEntry {
    item: ImageCacheItem,
    last_used: u64,
}

/// Bounded LRU GPU texture cache so scrolling through hundreds of mods never
/// leaks decoded RGBA bitmaps.
pub(crate) struct LruImageCache {
    entries: HashMap<u64, CachedEntry>,
    clock: u64,
    max_entries: usize,
}

impl LruImageCache {
    pub(crate) fn new(max_entries: usize, cx: &mut App) -> Entity<Self> {
        let capacity = max_entries.max(1);
        let entity = cx.new(|_| Self {
            entries: HashMap::with_capacity(capacity + 1),
            clock: 0,
            max_entries: capacity,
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

    /// Hot-path lookup using a precomputed hash key, avoiding path hashing and
    /// `Resource` construction on cache hits.
    pub(crate) fn load_path(
        &mut self,
        key: u64,
        path: &Arc<Path>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.touch_or_insert(key, window, cx, || Resource::Path(Arc::clone(path)))
    }

    fn touch_or_insert(
        &mut self,
        key: u64,
        window: &mut Window,
        cx: &mut App,
        make_resource: impl FnOnce() -> Resource,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;

        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = tick;
            return entry.item.use_image(window);
        }

        while self.entries.len() >= self.max_entries {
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

        let resource = make_resource();
        let item = ImageCacheItem::new(&resource, cx);
        let result = item.use_image(window);
        self.entries.insert(
            key,
            CachedEntry {
                item,
                last_used: tick,
            },
        );
        result
    }
}

impl ImageCache for LruImageCache {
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
        self.touch_or_insert(key, window, cx, || resource.clone())
    }
}

/// Precomputed hash key matching [`LruImageCache`]'s lookup for `Resource::Path`.
pub(crate) fn path_cache_key(path: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}
