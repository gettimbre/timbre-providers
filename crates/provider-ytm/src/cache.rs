//! Insertion-ordered map with a hard entry cap for caches that grow with
//! traffic.

use std::collections::HashMap;
use std::hash::Hash;

pub(crate) struct Capped<K, V> {
    cap: usize,
    seq: u64,
    map: HashMap<K, (u64, V)>,
}

impl<K: Eq + Hash + Clone, V> Capped<K, V> {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            seq: 0,
            map: HashMap::new(),
        }
    }

    pub(crate) fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key).map(|(_, v)| v)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.map.iter().map(|(k, (_, v))| (k, v))
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        self.map.retain(|k, (_, v)| keep(k, v));
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    /// At the cap, `stale` entries go first, then the oldest inserted.
    pub(crate) fn insert(&mut self, key: K, value: V, stale: impl Fn(&V) -> bool) {
        if !self.map.contains_key(&key) && self.map.len() >= self.cap {
            self.map.retain(|_, (_, v)| !stale(v));
            while self.map.len() >= self.cap {
                let Some(oldest) = self
                    .map
                    .iter()
                    .min_by_key(|(_, (seq, _))| *seq)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                self.map.remove(&oldest);
            }
        }
        self.seq += 1;
        self.map.insert(key, (self.seq, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_drops_stale_then_oldest() {
        let mut c = Capped::new(3);
        c.insert(1, 10, |_| false);
        c.insert(2, 0, |_| false);
        c.insert(3, 30, |_| false);
        c.insert(4, 40, |v| *v == 0);
        assert_eq!(c.len(), 3);
        assert!(c.get(&2).is_none());
        assert!(c.get(&1).is_some());
        c.insert(5, 50, |_| false);
        assert_eq!(c.len(), 3);
        assert!(c.get(&1).is_none());
        c.insert(3, 31, |_| false);
        assert_eq!(c.len(), 3);
        assert_eq!(c.get(&3), Some(&31));
        for i in 0..1000 {
            c.insert(100 + i, i, |_| false);
        }
        assert_eq!(c.len(), 3);
    }
}
