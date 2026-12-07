use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn unavailable_workers_process_each_chunk_once_in_result_order() {
    let items: [usize; 8] = std::array::from_fn(|i| i);
    for all_unavailable in [false, true] {
        let visits: [AtomicUsize; 8] = std::array::from_fn(|_| AtomicUsize::new(0));
        let process = |slice: &[usize]| {
            for &item in slice {
                visits[item].fetch_add(1, Ordering::Relaxed);
            }
            slice.to_vec()
        };
        let results = thread::scope(|scope| {
            collect_chunks(&items, 2, &process, |slice| {
                if all_unavailable || slice[0] == 4 {
                    Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "thread unavailable",
                    ))
                } else {
                    thread::Builder::new().spawn_scoped(scope, move || process(slice))
                }
            })
        });
        assert_eq!(results, [vec![0, 1], vec![2, 3], vec![4, 5], vec![6, 7]]);
        assert!(visits.iter().all(|n| n.load(Ordering::Relaxed) == 1));
    }
}

#[test]
fn panicking_chunk_is_not_retried_as_a_spawn_failure() {
    let visits = AtomicUsize::new(0);
    let process = |slice: &[usize]| {
        if slice == [1] {
            visits.fetch_add(1, Ordering::Relaxed);
            panic!("chunk failed");
        }
    };
    let result = std::panic::catch_unwind(|| {
        thread::scope(|scope| {
            collect_chunks(&[0, 1], 1, &process, |slice| {
                thread::Builder::new().spawn_scoped(scope, move || process(slice))
            })
        })
    });
    assert!(result.is_err());
    assert_eq!(visits.load(Ordering::Relaxed), 1);
}
