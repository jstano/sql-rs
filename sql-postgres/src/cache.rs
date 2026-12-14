//! A small per-connection LRU cache of prepared statements.

use std::collections::HashMap;
use tokio_postgres::Statement;
use tokio_postgres::error::SqlState;

/// Default number of prepared statements kept per connection.
pub(crate) const DEFAULT_CAPACITY: usize = 100;

/// Least-recently-used map from SQL text to a value. Capacity 0 stores nothing.
///
/// Recency is a monotonically increasing tick; eviction scans for the smallest one,
/// which is fine at the capacities a statement cache uses.
pub(crate) struct Lru<V> {
    capacity: usize,
    tick: u64,
    entries: HashMap<String, (V, u64)>,
}

impl<V> Lru<V> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            tick: 0,
            entries: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Changes the capacity, evicting the least recently used entries that no longer fit.
    pub(crate) fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        while self.entries.len() > capacity {
            self.evict_oldest();
        }
    }

    /// Returns the value and marks it most recently used.
    pub(crate) fn get(&mut self, key: &str) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        self.entries.get_mut(key).map(|(value, used)| {
            *used = tick;
            &*value
        })
    }

    /// Inserts (or replaces) a value as the most recently used, evicting the oldest
    /// entry when full. Does nothing when the capacity is 0.
    pub(crate) fn insert(&mut self, key: String, value: V) {
        if self.capacity == 0 {
            return;
        }
        self.tick += 1;
        if !self.entries.contains_key(&key) && self.entries.len() >= self.capacity {
            self.evict_oldest();
        }
        self.entries.insert(key, (value, self.tick));
    }

    pub(crate) fn remove(&mut self, key: &str) {
        self.entries.remove(key);
    }

    fn evict_oldest(&mut self) {
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, (_, used))| *used)
            .map(|(key, _)| key.clone());
        if let Some(key) = oldest {
            self.entries.remove(&key);
        }
    }
}

pub(crate) type StatementCache = Lru<Statement>;

/// Whether `error` means a cached statement went stale after DDL: PostgreSQL's
/// "cached plan must not change result type" (0A000), or a type that no longer
/// exists (42704).
pub(crate) fn is_stale(error: &tokio_postgres::Error) -> bool {
    matches!(
        error.code(),
        Some(code) if *code == SqlState::FEATURE_NOT_SUPPORTED || *code == SqlState::UNDEFINED_OBJECT
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_the_least_recently_used() {
        let mut lru = Lru::new(2);
        lru.insert("a".into(), 1);
        lru.insert("b".into(), 2);
        assert_eq!(lru.get("a"), Some(&1)); // a is now newer than b
        lru.insert("c".into(), 3);
        assert_eq!(lru.len(), 2);
        assert_eq!(lru.get("b"), None);
        assert_eq!(lru.get("a"), Some(&1));
        assert_eq!(lru.get("c"), Some(&3));
    }

    #[test]
    fn replacing_a_key_does_not_evict() {
        let mut lru = Lru::new(2);
        lru.insert("a".into(), 1);
        lru.insert("b".into(), 2);
        lru.insert("a".into(), 10);
        assert_eq!(lru.len(), 2);
        assert_eq!(lru.get("a"), Some(&10));
        assert_eq!(lru.get("b"), Some(&2));
    }

    #[test]
    fn capacity_zero_stores_nothing() {
        let mut lru = Lru::new(0);
        lru.insert("a".into(), 1);
        assert_eq!(lru.len(), 0);
        assert_eq!(lru.get("a"), None);
    }

    #[test]
    fn remove_and_shrink() {
        let mut lru = Lru::new(3);
        lru.insert("a".into(), 1);
        lru.insert("b".into(), 2);
        lru.insert("c".into(), 3);
        lru.remove("b");
        assert_eq!(lru.len(), 2);
        lru.set_capacity(1);
        assert_eq!(lru.len(), 1);
        assert_eq!(lru.get("c"), Some(&3)); // the newest survives
        lru.set_capacity(0);
        assert_eq!(lru.len(), 0);
        assert_eq!(lru.capacity(), 0);
    }
}
