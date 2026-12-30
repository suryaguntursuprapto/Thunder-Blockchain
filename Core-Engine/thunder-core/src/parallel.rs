// ---------------------------------------------------------------------------
//  Thunder Blockchain — Work on all cores
// ---------------------------------------------------------------------------
//  Splits independent work over the machine's cores. Callers combine the
//  parts in their original order, so no result depends on how many cores
//  there were: every node computes the same thing.
// ---------------------------------------------------------------------------

/// Run `work` on consecutive parts of `items`, on all cores, and return the
/// results in the order of the parts. Fewer than `serial_below` items run on
/// this thread, as one part: starting threads would cost more.
pub fn chunks<T: Sync, R: Send>(
    items: &[T],
    serial_below: usize,
    work: impl Fn(&[T]) -> R + Sync,
) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    if items.len() < serial_below.max(2) || threads == 1 {
        return vec![work(items)];
    }
    let size = items.len().div_ceil(threads);
    let work = &work;
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(size)
            .map(|part| scope.spawn(move || work(part)))
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().expect("parallel work panicked"))
            .collect()
    })
}

/// `f` of every item, on all cores, in the items' order.
pub fn map<T: Sync, R: Send>(
    items: &[T],
    serial_below: usize,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    chunks(items, serial_below, |part| {
        part.iter().map(&f).collect::<Vec<R>>()
    })
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_results_keep_their_order() {
        let items: Vec<u64> = (0..10_000).collect();
        assert_eq!(
            map(&items, 16, |x| x * 2),
            items.iter().map(|x| x * 2).collect::<Vec<_>>()
        );
        assert_eq!(map(&items[..3], 16, |x| x + 1), vec![1, 2, 3]);
        let sums = chunks(&items, 16, |part| part.iter().sum::<u64>());
        assert_eq!(sums.iter().sum::<u64>(), items.iter().sum::<u64>());
        assert!(map(&[] as &[u64], 16, |x| *x).is_empty());
    }
}
