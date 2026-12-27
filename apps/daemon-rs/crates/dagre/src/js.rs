//! The JavaScript object, number and array behaviour that dagre's results depend on.
use indexmap::IndexMap;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

/// A node id, edge name or dummy id. Cheap to clone.
pub type Name = Rc<str>;

/// A JS object used as a map: keys that look like array indices ("0", "17") come first, in numeric order, then the
/// others in insertion order. Node ids such as "2" make this visible in a layout.
#[derive(Clone, Debug)]
pub struct JsMap<V> {
    indices: BTreeMap<u32, (Name, V)>,
    names: IndexMap<Name, V>,
}
impl<V> Default for JsMap<V> {
    fn default() -> Self {
        Self { indices: BTreeMap::new(), names: IndexMap::new() }
    }
}

fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    key.parse::<u32>().ok().filter(|n| *n != u32::MAX)
}

impl<V> JsMap<V> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn get(&self, key: &str) -> Option<&V> {
        match array_index(key) {
            Some(index) => self.indices.get(&index).map(|(_, value)| value),
            None => self.names.get(key),
        }
    }
    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        match array_index(key) {
            Some(index) => self.indices.get_mut(&index).map(|(_, value)| value),
            None => self.names.get_mut(key),
        }
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    /// Sets a value; an existing key keeps its place.
    pub fn insert(&mut self, key: Name, value: V) {
        match array_index(&key) {
            Some(index) => {
                self.indices.insert(index, (key, value));
            }
            None => {
                self.names.insert(key, value);
            }
        }
    }
    /// `delete object[key]`.
    pub fn remove(&mut self, key: &str) -> Option<V> {
        match array_index(key) {
            Some(index) => self.indices.remove(&index).map(|(_, value)| value),
            None => self.names.shift_remove(key),
        }
    }
    pub fn len(&self) -> usize {
        self.indices.len() + self.names.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn iter(&self) -> impl Iterator<Item = (&Name, &V)> {
        self.indices.values().map(|(key, value)| (key, value)).chain(self.names.iter())
    }
    pub fn keys(&self) -> impl Iterator<Item = &Name> {
        self.iter().map(|(key, _)| key)
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }
}

/// `a > b` for strings: by UTF-16 unit.
pub fn greater(a: &str, b: &str) -> bool {
    a.encode_utf16().cmp(b.encode_utf16()) == Ordering::Greater
}

/// `Math.min(a, b)`: NaN wins, and -0 is below 0.
pub fn min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}
/// `Math.max(a, b)`.
pub fn max(a: f64, b: f64) -> f64 {
    -min(-a, -b)
}
/// `Math.min(...values)`: Infinity for none.
pub fn min_of(values: impl IntoIterator<Item = f64>) -> f64 {
    values.into_iter().fold(f64::INFINITY, min)
}
/// `Math.max(...values)`: -Infinity for none.
pub fn max_of(values: impl IntoIterator<Item = f64>) -> f64 {
    values.into_iter().fold(f64::NEG_INFINITY, max)
}

/// A number property read in arithmetic: `undefined` is NaN.
pub fn num(value: Option<f64>) -> f64 {
    value.unwrap_or(f64::NAN)
}
/// A number property used in a condition: `undefined`, 0 and NaN are false.
pub fn truthy(value: Option<f64>) -> bool {
    value.is_some_and(|n| n != 0.0 && !n.is_nan())
}
/// A number used as an array index.
pub fn index(value: f64) -> Option<usize> {
    (value >= 0.0 && value.fract() == 0.0 && value < 1e9).then_some(value as usize)
}

/// `array.sort((a, b) => compare(a, b))`: stable, and a NaN result means equal. The comparator may be inconsistent
/// (dagre's is with NaN barycenters), which `slice::sort_by` may answer with a panic; the short-array path is V8's
/// own (make one run, then binary insertion).
pub fn sort_by<T: Clone>(items: &mut Vec<T>, compare: impl Fn(&T, &T) -> f64) {
    sort_slice(items, &compare);
}
fn sort_slice<T: Clone>(items: &mut [T], compare: &impl Fn(&T, &T) -> f64) {
    let n = items.len();
    if n < 2 {
        return;
    }
    if n >= 64 {
        let (left, right) = items.split_at_mut(n / 2);
        sort_slice(left, compare);
        sort_slice(right, compare);
        let (left, right) = (left.to_vec(), right.to_vec());
        let (mut l, mut r) = (left.into_iter().peekable(), right.into_iter().peekable());
        for slot in items {
            let from_right = match (l.peek(), r.peek()) {
                (Some(a), Some(b)) => compare(b, a) < 0.0,
                (None, _) => true,
                _ => false,
            };
            if let Some(item) = if from_right { r.next() } else { l.next() } {
                *slot = item;
            }
        }
        return;
    }
    let descending = compare(&items[1], &items[0]) < 0.0;
    let mut run = 2;
    while run < n && (compare(&items[run], &items[run - 1]) < 0.0) == descending {
        run += 1;
    }
    if descending {
        items[..run].reverse();
    }
    for start in run..n {
        let (mut left, mut right) = (0, start);
        while left < right {
            let mid = left + (right - left) / 2;
            if compare(&items[start], &items[mid]) < 0.0 {
                right = mid;
            } else {
                left = mid + 1;
            }
        }
        items[left..=start].rotate_right(1);
    }
}
