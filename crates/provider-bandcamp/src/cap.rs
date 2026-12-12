//! Hard cap for in-memory maps that grow with traffic.

use std::collections::HashMap;
use std::hash::Hash;

/// Makes room for inserting `key`: expired entries go first, then the oldest.
pub(crate) fn make_room<K: Eq + Hash + Clone, V>(
    map: &mut HashMap<K, V>,
    key: &K,
    cap: usize,
    expired: impl Fn(&V) -> bool,
    stored_at: impl Fn(&V) -> u64,
) {
    if map.len() < cap || map.contains_key(key) {
        return;
    }
    map.retain(|_, v| !expired(v));
    while map.len() >= cap {
        let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| stored_at(v))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_go_before_oldest() {
        let mut m: HashMap<u32, (u64, bool)> = HashMap::new();
        m.insert(1, (1, false));
        m.insert(2, (2, true));
        m.insert(3, (3, false));
        make_room(&mut m, &4, 3, |v| v.1, |v| v.0);
        assert_eq!(m.len(), 2);
        assert!(m.contains_key(&1) && m.contains_key(&3));
        m.insert(4, (4, false));
        make_room(&mut m, &5, 3, |v| v.1, |v| v.0);
        assert!(!m.contains_key(&1));
        assert_eq!(m.len(), 2);
        make_room(&mut m, &3, 2, |v| v.1, |v| v.0);
        assert_eq!(m.len(), 2);
    }
}
