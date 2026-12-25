//! `Array.prototype.sort`. Rust's own `sort_by` panics on a comparator that contradicts itself (`a < b ? -1 : 1`,
//! a `NaN` difference); JS just returns some order. Use these wherever the comparator is a port of a TS one.
use std::cmp::Ordering;

/// `list.sort()`: by UTF-16 units.
pub fn sort<S: AsRef<str>>(list: &mut Vec<S>) {
    sort_by(list, |a, b| crate::str16::compare(a.as_ref(), b.as_ref()));
}
/// `list.sort((a, b) => number)`: negative puts `a` first, `NaN` counts as 0.
pub fn sort_by_num<T>(list: &mut Vec<T>, mut compare: impl FnMut(&T, &T) -> f64) {
    sort_by(list, |a, b| compare(a, b).partial_cmp(&0.0).unwrap_or(Ordering::Equal));
}
/// `list.sort(compare)`: stable, never panics. For chained TS comparators (`x || y`) use `Ordering::then_with`.
pub fn sort_by<T>(list: &mut Vec<T>, mut compare: impl FnMut(&T, &T) -> Ordering) {
    let n = list.len();
    if n < 2 {
        return;
    }
    // V8's TimSort without its galloping: natural runs, short ones extended by binary insertion, merged in the same order.
    let mut order: Vec<usize> = (0..n).collect();
    let items = &list[..];
    let mut less = |a: usize, b: usize| compare(&items[a], &items[b]) == Ordering::Less;
    let min_run = {
        let (mut m, mut r) = (n, 0);
        while m >= 64 {
            r |= m & 1;
            m >>= 1;
        }
        m + r
    };
    // (start, length) of each pending run.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut low = 0;
    while low < n {
        let mut run = 1;
        if low + 1 < n {
            run = 2;
            let descending = less(order[low + 1], order[low]);
            while low + run < n && less(order[low + run], order[low + run - 1]) == descending {
                run += 1;
            }
            if descending {
                order[low..low + run].reverse();
            }
        }
        let want = min_run.min(n - low);
        for i in run..want {
            let pivot = order[low + i];
            let (mut left, mut right) = (low, low + i);
            while left < right {
                let mid = left + (right - left) / 2;
                if less(pivot, order[mid]) { right = mid } else { left = mid + 1 }
            }
            order.copy_within(left..low + i, left + 1);
            order[left] = pivot;
        }
        run = run.max(want);
        runs.push((low, run));
        low += run;
        while runs.len() > 1 {
            let k = runs.len() - 2;
            let l = |i: usize| runs[i].1;
            if (k > 0 && l(k - 1) <= l(k) + l(k + 1)) || (k > 1 && l(k - 2) <= l(k - 1) + l(k)) {
                let at = if l(k - 1) < l(k + 1) { k - 1 } else { k };
                merge(&mut order, &mut runs, at, &mut less);
            } else if l(k) <= l(k + 1) {
                merge(&mut order, &mut runs, k, &mut less);
            } else {
                break;
            }
        }
    }
    while runs.len() > 1 {
        let k = runs.len() - 2;
        let at = if k > 0 && runs[k - 1].1 < runs[k + 1].1 { k - 1 } else { k };
        merge(&mut order, &mut runs, at, &mut less);
    }
    let mut taken: Vec<Option<T>> = std::mem::take(list).into_iter().map(Some).collect();
    list.extend(order.into_iter().filter_map(|i| taken[i].take()));
}
fn merge(order: &mut [usize], runs: &mut Vec<(usize, usize)>, at: usize, less: &mut impl FnMut(usize, usize) -> bool) {
    let ((start, a), (middle, b)) = (runs[at], runs[at + 1]);
    runs[at].1 = a + b;
    runs.remove(at + 1);
    let left = order[start..middle].to_vec();
    let (mut i, mut j) = (0, middle);
    let end = middle + b;
    let mut out = start;
    while i < left.len() {
        if j < end && less(order[j], left[i]) {
            order[out] = order[j];
            j += 1;
        } else {
            order[out] = left[i];
            i += 1;
        }
        out += 1;
    }
}
