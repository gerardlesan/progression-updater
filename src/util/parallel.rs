//! Bounded scoped thread-pool helper replacing hand-rolled `available_parallelism` loops.

use std::thread;

/// Maps `f` over `items` across at most `max_workers` threads, preserving input chunk order.
pub fn parallel_map<T, R, F>(items: &[T], max_workers: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let workers = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, max_workers.max(1))
        .min(items.len());
    if workers <= 1 || items.len() <= 2 {
        return items.iter().map(f).collect();
    }
    let chunk_size = items.len().div_ceil(workers);
    let mut results = Vec::with_capacity(items.len());
    let f_ref = &f;
    thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| scope.spawn(move || chunk.iter().map(f_ref).collect::<Vec<_>>()))
            .collect();
        for handle in handles {
            if let Ok(part) = handle.join() {
                results.extend(part);
            }
        }
    });
    results
}
