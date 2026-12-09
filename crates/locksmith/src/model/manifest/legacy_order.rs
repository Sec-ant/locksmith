//! pnpm 9–11 select the first result of a JavaScript Array.sort whose
//! comparator returns only -1/+1 and is not a total order. In particular,
//! two intersecting ranges can each compare less than the other. Rust's
//! sort API requires a total order; even a fold yields different results.
//!
//! Reproduce the comparison schedule of Node/V8's TimSort (run detection,
//! binary insertion and adaptive merging), rather than depend on the host
//! Rust sort implementation. Node's pinned runtime is the reference for
//! this intentionally engine-dependent upstream rule. See Node v24.12.0,
//! deps/v8/third_party/v8/builtins/array-sort.tq, for the sort semantics.

pub(super) fn order<T: Copy>(items: &mut [T], less: impl Fn(T, T) -> bool) {
    let mut min_run = items.len();
    let mut remainder = 0;
    while min_run >= 64 {
        remainder |= min_run & 1;
        min_run >>= 1;
    }
    min_run += remainder;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    let mut gallop = 7;
    while start < items.len() {
        let rest = &mut items[start..];
        let mut end = 1;
        if rest.len() > 1 {
            let descending = less(rest[1], rest[0]);
            end = 2;
            while end < rest.len() && less(rest[end], rest[end - 1]) == descending {
                end += 1;
            }
            if descending {
                rest[..end].reverse();
            }
        }
        let target = end.max(min_run.min(rest.len()));
        for index in end..target {
            let pivot = rest[index];
            let mut lo = 0;
            let mut hi = index;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if less(pivot, rest[mid]) {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            rest.copy_within(lo..index, lo + 1);
            rest[lo] = pivot;
        }
        runs.push((start, target));
        start += target;
        collapse(items, &mut runs, false, &less, &mut gallop);
    }
    collapse(items, &mut runs, true, &less, &mut gallop);
}

fn collapse<T: Copy>(
    items: &mut [T],
    runs: &mut Vec<(usize, usize)>,
    force: bool,
    less: &impl Fn(T, T) -> bool,
    gallop: &mut usize,
) {
    while runs.len() >= 2 {
        let n = runs.len() - 2;
        let len = |i: usize| runs[i].1;
        let violates = |i: usize| i >= 2 && len(i - 2) <= len(i - 1) + len(i);
        let merge = if force {
            // Normal collapse established L[i] > L[i+1] + L[i+2]
            // (and the last pair is strictly decreasing). By backwards
            // induction L[i] also exceeds the sum of L[i+2..].
            // Force merges a suffix, so V8's earlier-neighbor comparison
            // can never select that neighbor here; merge the rightmost pair.
            n
        } else if violates(n + 1) || violates(n) {
            if len(n - 1) < len(n + 1) { n - 1 } else { n }
        } else if len(n) <= len(n + 1) {
            n
        } else {
            break;
        };
        let (start, left_len) = runs[merge];
        let middle = start + left_len;
        let end = middle + len(merge + 1);
        merge_runs(&mut items[start..end], left_len, less, gallop);
        runs[merge].1 = end - start;
        runs.remove(merge + 1);
    }
}

// Exponential search from the endpoint selected by the merge. Two different
// predicates are essential because less(a,b) need not imply !less(b,a).
fn bound<T: Copy>(items: &[T], hint: usize, precedes: impl Fn(T) -> bool) -> usize {
    let mut step = 1usize;
    let mut previous = 0;
    let (mut lo, mut hi);
    if precedes(items[hint]) {
        let limit = items.len() - hint;
        while step < limit && precedes(items[hint + step]) {
            previous = step;
            step = step.saturating_mul(2).saturating_add(1);
        }
        lo = hint + previous + 1;
        hi = hint + step.min(limit);
    } else {
        let limit = hint + 1;
        while step < limit && !precedes(items[hint - step]) {
            previous = step;
            step = step.saturating_mul(2).saturating_add(1);
        }
        lo = limit - step.min(limit);
        hi = hint - previous;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if precedes(items[mid]) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

fn merge_runs<T: Copy>(
    items: &mut [T],
    middle: usize,
    less: &impl Fn(T, T) -> bool,
    gallop: &mut usize,
) {
    let (left, right) = items.split_at(middle);
    let skip = bound(left, 0, |item| !less(right[0], item));
    if skip == left.len() {
        return;
    }
    let take = bound(right, right.len() - 1, |item| {
        less(item, left[left.len() - 1])
    });
    if take == 0 {
        return;
    }
    let l = left[skip..].to_vec();
    let r = right[..take].to_vec();
    let output = &mut items[skip..middle + take];
    if l.len() <= r.len() {
        merge_forward(output, &l, &r, less, gallop);
    } else {
        merge_backward(output, &l, &r, less, gallop);
    }
}

// A forward merge reserves the last left element, and a backward merge
// reserves the first right element. This is observable with an inconsistent
// comparison, as are the asymmetric searches used during galloping.
fn merge_forward<T: Copy>(
    out: &mut [T],
    mut left: &[T],
    mut right: &[T],
    less: &impl Fn(T, T) -> bool,
    gallop: &mut usize,
) {
    let mut pos = 0;
    let pop = |out: &mut [T], pos: &mut usize, run: &mut &[T], count: usize| {
        out[*pos..*pos + count].copy_from_slice(&run[..count]);
        *run = &run[count..];
        *pos += count;
    };
    pop(out, &mut pos, &mut right, 1);
    'merge: while left.len() > 1 && !right.is_empty() {
        let (mut a, mut b) = (0, 0);
        while a < *gallop && b < *gallop {
            if less(right[0], left[0]) {
                pop(out, &mut pos, &mut right, 1);
                b += 1;
                a = 0;
                if right.is_empty() {
                    break 'merge;
                }
            } else {
                pop(out, &mut pos, &mut left, 1);
                a += 1;
                b = 0;
                if left.len() == 1 {
                    break 'merge;
                }
            }
        }
        *gallop += 1;
        loop {
            *gallop = gallop.saturating_sub(1).max(1);
            a = bound(left, 0, |item| !less(right[0], item));
            pop(out, &mut pos, &mut left, a);
            if left.len() <= 1 {
                break 'merge;
            }
            pop(out, &mut pos, &mut right, 1);
            if right.is_empty() {
                break 'merge;
            }
            b = bound(right, 0, |item| less(item, left[0]));
            pop(out, &mut pos, &mut right, b);
            if right.is_empty() {
                break 'merge;
            }
            pop(out, &mut pos, &mut left, 1);
            if left.len() == 1 {
                break 'merge;
            }
            if a < 7 && b < 7 {
                break;
            }
        }
        *gallop += 1;
    }
    let remaining = right.len();
    pop(out, &mut pos, &mut right, remaining);
    let remaining = left.len();
    pop(out, &mut pos, &mut left, remaining);
}

fn merge_backward<T: Copy>(
    out: &mut [T],
    mut left: &[T],
    mut right: &[T],
    less: &impl Fn(T, T) -> bool,
    gallop: &mut usize,
) {
    let mut pos = out.len();
    let pop = |out: &mut [T], pos: &mut usize, run: &mut &[T], count: usize| {
        let split = run.len() - count;
        out[*pos - count..*pos].copy_from_slice(&run[split..]);
        *run = &run[..split];
        *pos -= count;
    };
    pop(out, &mut pos, &mut left, 1);
    'merge: while !left.is_empty() && right.len() > 1 {
        let (mut a, mut b) = (0, 0);
        while a < *gallop && b < *gallop {
            if less(right[right.len() - 1], left[left.len() - 1]) {
                pop(out, &mut pos, &mut left, 1);
                a += 1;
                b = 0;
                if left.is_empty() {
                    break 'merge;
                }
            } else {
                pop(out, &mut pos, &mut right, 1);
                b += 1;
                a = 0;
                if right.len() == 1 {
                    break 'merge;
                }
            }
        }
        *gallop += 1;
        loop {
            *gallop = gallop.saturating_sub(1).max(1);
            a = left.len()
                - bound(left, left.len() - 1, |item| {
                    !less(right[right.len() - 1], item)
                });
            pop(out, &mut pos, &mut left, a);
            if left.is_empty() {
                break 'merge;
            }
            pop(out, &mut pos, &mut right, 1);
            if right.len() == 1 {
                break 'merge;
            }
            b = right.len()
                - bound(right, right.len() - 1, |item| {
                    less(item, left[left.len() - 1])
                });
            pop(out, &mut pos, &mut right, b);
            if right.len() <= 1 {
                break 'merge;
            }
            pop(out, &mut pos, &mut left, 1);
            if left.is_empty() {
                break 'merge;
            }
            if a < 7 && b < 7 {
                break;
            }
        }
        *gallop += 1;
    }
    let remaining = left.len();
    pop(out, &mut pos, &mut left, remaining);
    let remaining = right.len();
    pop(out, &mut pos, &mut right, remaining);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_schedule_matches_pinned_node_sort() {
        // scripts/override-order-oracle.mjs reproduces whole-sort digests
        // from Node 24.22.3's Array.sort for identical
        // integer-generated inputs. Include symmetric overlap, asymmetric
        // wildcard-like relation, strict total order, and two inconsistent
        // comparator families. Sizes straddle minrun and merge boundaries.
        let expected = [0x3710e6f7, 0x6554149b, 0xbff3cf83, 0x343de7cd, 0xcb06cf1];
        let sizes = [
            0, 1, 2, 3, 4, 5, 9, 16, 31, 32, 33, 62, 63, 64, 65, 66, 100, 127, 128, 129, 255, 256,
            257, 511, 512, 513, 1024,
        ];
        for (mode, expected) in expected.into_iter().enumerate() {
            let mut hash = 0x811c9dc5_u32;
            for size in sizes {
                for seed in 1..=30 {
                    let mut state = seed;
                    let mut rnd = || {
                        state = u32::wrapping_add(u32::wrapping_mul(state, 1664525), 1013904223);
                        state
                    };
                    let mut a: Vec<_> = (0..size)
                        .map(|i| [i, rnd() % 31, rnd() % 31, rnd() % 4])
                        .collect();
                    let lo = |x: [u32; 4]| x[1].min(x[2]);
                    let hi = |x: [u32; 4]| x[1].max(x[2]);
                    order(&mut a, |x, y| {
                        let overlap = lo(x) <= hi(y) && lo(y) <= hi(x);
                        match mode {
                            0 => overlap,
                            1 => overlap || x[3] == 0,
                            2 => x[1] < y[1] || (x[1] == y[1] && x[0] > y[0]),
                            3 => x[1] == y[1],
                            _ => (x[0] + 7).wrapping_mul(y[0] + 19) % 17 < 8,
                        }
                    });
                    for x in a {
                        hash = (hash ^ x[0]).wrapping_mul(16777619);
                    }
                }
            }
            assert_eq!(hash, expected, "relation {mode}");
        }
    }
}
