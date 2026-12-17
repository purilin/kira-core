//! Short-TTL in-memory cache for adapter client token authentication.
//!
//! Avoids redundant SQLite reads on every WebSocket ping, action dispatch,
//! and media frame on low-power hosts (e.g. ZTE F50), while preserving immediate
//! invalidation on token rotation/revocation and disconnect.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const DEFAULT_TTL: Duration = Duration::from_secs(3);

pub(crate) struct AuthCache {
    ttl: Duration,
    entries: Mutex<HashMap<String, (String, Instant)>>,
}

impl Default for AuthCache {
    fn default() -> Self {
        Self::new(DEFAULT_TTL)
    }
}

impl AuthCache {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Returns true only when `(client_id, digest)` was recently verified and has not expired.
    pub(crate) fn is_fresh(&self, client_id: &str, digest: &str) -> bool {
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match entries.get(client_id) {
            Some((cached_digest, expires_at)) if *expires_at > now && cached_digest == digest => {
                true
            }
            Some((_, expires_at)) if *expires_at <= now => {
                entries.remove(client_id);
                false
            }
            _ => false,
        }
    }

    /// Caches a verified `(client_id, digest)` pair for `self.ttl`.
    pub(crate) fn record_valid(&self, client_id: &str, digest: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.insert(
            client_id.to_owned(),
            (digest.to_owned(), Instant::now() + self.ttl),
        );
    }

    /// Immediately removes any cached authentication entry for `client_id`.
    pub(crate) fn invalidate(&self, client_id: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.remove(client_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_valid_digest_and_invalidates_immediately() {
        let cache = AuthCache::new(Duration::from_secs(5));
        assert!(!cache.is_fresh("client-a", "digest-1"));
        cache.record_valid("client-a", "digest-1");
        assert!(cache.is_fresh("client-a", "digest-1"));
        assert!(!cache.is_fresh("client-a", "digest-2"));
        cache.invalidate("client-a");
        assert!(!cache.is_fresh("client-a", "digest-1"));
    }

    #[test]
    fn expires_entries_after_ttl() {
        let cache = AuthCache::new(Duration::from_millis(15));
        cache.record_valid("client-b", "digest-1");
        assert!(cache.is_fresh("client-b", "digest-1"));
        std::thread::sleep(Duration::from_millis(25));
        assert!(!cache.is_fresh("client-b", "digest-1"));
    }
}
