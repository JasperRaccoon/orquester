//! Port of graphlib/lib/data/priority-queue.ts.
use crate::js::Name;
use rt_core::{Error, Result};
use std::collections::HashMap;

/// A min-priority queue of node ids.
#[derive(Clone, Debug, Default)]
pub struct PriorityQueue {
    arr: Vec<(Name, f64)>,
    key_indices: HashMap<Name, usize>,
}
impl PriorityQueue {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn size(&self) -> usize {
        self.arr.len()
    }
    pub fn keys(&self) -> Vec<Name> {
        self.arr.iter().map(|(key, _)| key.clone()).collect()
    }
    pub fn has(&self, key: &str) -> bool {
        self.key_indices.contains_key(key)
    }
    pub fn priority(&self, key: &str) -> Option<f64> {
        self.key_indices.get(key).map(|i| self.arr[*i].1)
    }
    pub fn min(&self) -> Result<Name> {
        self.arr.first().map(|(key, _)| key.clone()).ok_or_else(|| Error::new("Queue underflow"))
    }
    /// Whether the key was new.
    pub fn add(&mut self, key: &str, priority: f64) -> bool {
        if self.has(key) {
            return false;
        }
        let index = self.arr.len();
        self.key_indices.insert(key.into(), index);
        self.arr.push((key.into(), priority));
        self.sift_up(index);
        true
    }
    pub fn remove_min(&mut self) -> Result<Name> {
        if self.arr.is_empty() {
            return Err(Error::new("Queue underflow"));
        }
        self.swap(0, self.arr.len() - 1);
        let (key, _) = self.arr.pop().ok_or_else(|| Error::new("Queue underflow"))?;
        self.key_indices.remove(&key);
        self.heapify(0);
        Ok(key)
    }
    /// Lowers a key's priority; raising it, or an unknown key, is an error.
    pub fn decrease(&mut self, key: &str, priority: f64) -> Result<()> {
        let index = *self.key_indices.get(key).ok_or_else(|| Error::new(format!("Key not found: {key}")))?;
        let current = self.arr[index].1;
        if priority > current {
            let text = |n: f64| ryu_js::Buffer::new().format(n).to_string();
            return Err(Error::new(format!("New priority is greater than current priority. Key: {key} Old: {} New: {}", text(current), text(priority))));
        }
        self.arr[index].1 = priority;
        self.sift_up(index);
        Ok(())
    }
    fn heapify(&mut self, i: usize) {
        let (l, r) = (2 * i, 2 * i + 1);
        let mut smallest = i;
        if l < self.arr.len() {
            if self.arr[l].1 < self.arr[smallest].1 {
                smallest = l;
            }
            if r < self.arr.len() && self.arr[r].1 < self.arr[smallest].1 {
                smallest = r;
            }
            if smallest != i {
                self.swap(i, smallest);
                self.heapify(smallest);
            }
        }
    }
    fn sift_up(&mut self, mut index: usize) {
        let priority = self.arr[index].1;
        while index != 0 {
            let parent = index >> 1;
            if self.arr[parent].1 < priority {
                break;
            }
            self.swap(index, parent);
            index = parent;
        }
    }
    fn swap(&mut self, i: usize, j: usize) {
        self.arr.swap(i, j);
        self.key_indices.insert(self.arr[i].0.clone(), i);
        self.key_indices.insert(self.arr[j].0.clone(), j);
    }
}
