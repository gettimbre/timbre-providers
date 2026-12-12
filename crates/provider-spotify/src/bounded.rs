//! Hard cap for the per-account maps.

use std::collections::HashMap;
use std::hash::Hash;

pub(crate) const MAX_ACCOUNTS: usize = 256;

/// Makes room before `key` goes in: expired entries leave first, then the
/// oldest by `age`.
pub(crate) fn make_room<K, V, A>(
    map: &mut HashMap<K, V>,
    key: &K,
    cap: usize,
    expired: impl Fn(&V) -> bool,
    age: impl Fn(&V) -> A,
) where
    K: Eq + Hash + Clone,
    A: Ord,
{
    if map.len() < cap || map.contains_key(key) {
        return;
    }
    map.retain(|_, v| !expired(v));
    while map.len() >= cap {
        let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| age(v))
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
    fn expired_go_first_then_oldest() {
        let mut m: HashMap<u32, (bool, u32)> = HashMap::new();
        for i in 0..4 {
            m.insert(i, (i == 2, i));
        }
        make_room(&mut m, &9, 4, |v| v.0, |v| v.1);
        assert_eq!(m.len(), 3);
        assert!(!m.contains_key(&2));
        make_room(&mut m, &9, 3, |v| v.0, |v| v.1);
        assert!(!m.contains_key(&0));
        assert_eq!(m.len(), 2);
        make_room(&mut m, &1, 2, |v| v.0, |v| v.1);
        assert_eq!(m.len(), 2, "an existing key needs no room");
    }
}
