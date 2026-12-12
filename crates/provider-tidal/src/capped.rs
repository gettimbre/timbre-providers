//! Bounded insert for in-memory maps that grow with traffic.

use std::collections::HashMap;
use std::hash::Hash;

pub(crate) const CAP: usize = 256;

/// Inserts `key`; at `cap` drops expired entries first, then the lowest `stamp`.
pub(crate) fn insert<K: Hash + Eq + Clone, V>(
    map: &mut HashMap<K, V>,
    key: K,
    value: V,
    cap: usize,
    expired: impl Fn(&V) -> bool,
    stamp: impl Fn(&V) -> u64,
) {
    if !map.contains_key(&key) && map.len() >= cap {
        map.retain(|_, v| !expired(v));
        while map.len() >= cap {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, v)| stamp(v))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest);
        }
    }
    map.insert(key, value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_expired_then_oldest() {
        let mut m: HashMap<u32, u64> = HashMap::new();
        for k in 0..4 {
            insert(&mut m, k, u64::from(k) + 10, 4, |_| false, |v| *v);
        }
        insert(&mut m, 9, 99, 4, |v| *v == 12, |v| *v);
        assert!(!m.contains_key(&2) && m.contains_key(&0));
        insert(&mut m, 8, 98, 4, |_| false, |v| *v);
        assert_eq!(m.len(), 4);
        assert!(!m.contains_key(&0));
        insert(&mut m, 8, 1, 4, |_| false, |v| *v);
        assert_eq!((m.len(), m.get(&8)), (4, Some(&1)));
    }
}
