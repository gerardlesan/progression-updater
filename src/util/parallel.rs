//! Bounded scoped thread-pool helper replacing hand-rolled `available_parallelism` loops.

use std::panic;
use std::thread;

/// Maps `f` over `items` across at most `max_workers` threads, preserving input chunk order.
/// Propagates any worker panic instead of silently truncating results.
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
            match handle.join() {
                Ok(part) => results.extend(part),
                Err(payload) => panic::resume_unwind(payload),
            }
        }
    });
    results
}

#[cfg(test)]
mod tests {
    use super::parallel_map;

    #[test]
    fn preserves_input_order_across_workers() {
        let input: Vec<usize> = (0..64).collect();
        let out = parallel_map(&input, 4, |n| n * 3);
        let expected: Vec<usize> = (0..64).map(|n| n * 3).collect();
        assert_eq!(out, expected);
    }

    #[test]
    #[should_panic(expected = "worker boom")]
    fn propagates_worker_panic_instead_of_dropping_results() {
        let input: Vec<usize> = (0..16).collect();
        let _ = parallel_map(&input, 4, |n| {
            assert!(*n != 7, "worker boom");
            *n
        });
    }
}
