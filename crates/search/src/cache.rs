//! A short-lived answer cache, so a swarm asking the same thing sends one
//! request. It is a value the edge keeps in memory; it is never persisted.
use crate::{Count, Hit, Millis, Query};

/// How long answers are kept and how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheSettings {
    pub ttl: Millis,
    pub entries: usize,
}
impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            ttl: Millis(5 * 60_000),
            entries: 256,
        }
    }
}

/// A query as the cache compares it: case and spacing do not matter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key(String);
impl From<&Query> for Key {
    fn from(query: &Query) -> Self {
        Self(
            query
                .as_str()
                .to_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
}

#[derive(Debug)]
struct Entry {
    key: Key,
    /// How many results were asked for.
    count: Count,
    hits: Vec<Hit>,
    at: Millis,
}
impl Entry {
    fn fresh(&self, ttl: Millis, now: Millis) -> bool {
        now.0.saturating_sub(self.at.0) < ttl.0
    }
    /// It holds every result a request for `count` would get.
    fn covers(&self, count: Count) -> bool {
        self.count >= count || self.hits.len() < self.count.get()
    }
}

#[derive(Debug)]
pub struct Cache {
    settings: CacheSettings,
    entries: Vec<Entry>,
}
impl Cache {
    pub fn new(settings: CacheSettings) -> Self {
        Self {
            settings,
            entries: Vec::new(),
        }
    }

    /// A fresh answer to `query` with at most `count` results, if one is kept.
    pub fn get(&self, query: &Query, count: Count, now: Millis) -> Option<Vec<Hit>> {
        let key = Key::from(query);
        self.entries
            .iter()
            .find(|entry| entry.key == key && entry.fresh(self.settings.ttl, now) && entry.covers(count))
            .map(|entry| entry.hits.iter().take(count.get()).cloned().collect())
    }

    /// Keeps an answer, dropping expired ones and then the oldest beyond the bound.
    pub fn put(&mut self, query: &Query, count: Count, hits: Vec<Hit>, now: Millis) {
        let key = Key::from(query);
        let ttl = self.settings.ttl;
        self.entries.retain(|entry| entry.key != key && entry.fresh(ttl, now));
        if self.settings.entries == 0 {
            return;
        }
        if self.entries.len() >= self.settings.entries {
            let excess = self.entries.len() + 1 - self.settings.entries;
            // Entries are kept in insertion order, so the oldest come first.
            self.entries.drain(..excess);
        }
        self.entries.push(Entry {
            key,
            count,
            hits,
            at: now,
        });
    }
}

#[cfg(test)]
mod tests;
