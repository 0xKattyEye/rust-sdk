use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, VecDeque},
    fmt,
    hash::{BuildHasher, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};

use super::RoleClient;
use crate::{
    model::{CacheScope, ServerResult},
    service::{Peer, ServiceRole},
};

/// Maximum server-provided cache TTL honoured by the client response cache.
pub const MAX_CLIENT_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Configuration for the built-in MCP client response cache.
///
/// A cache is allocated per client [`Peer`]. Public responses may be reused
/// throughout that client connection. Private responses are additionally
/// partitioned by `private_partition`; changing the partition drops every
/// private entry while preserving public entries.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClientCacheConfig {
    /// Enables cache reads and writes.
    pub enabled: bool,
    /// TTL used when a backwards-compatible server omits `ttlMs`.
    ///
    /// The default is zero, which leaves such responses immediately stale.
    pub default_ttl: Duration,
    /// Upper bound applied to both server-provided and default TTLs.
    pub max_ttl: Duration,
    /// Stable opaque identity for the current authorization context.
    ///
    /// A single-principal client may leave this unset because each client owns
    /// its own in-memory store. Gateways or clients that change principals on an
    /// existing connection should set this value and update it whenever the
    /// authorization context changes.
    pub private_partition: Option<String>,
    /// Maximum number of responses retained by the in-memory cache.
    ///
    /// A value of zero disables the size limit.
    pub max_entries: usize,
    /// Serves an expired cached response when a re-fetch fails.
    ///
    /// SEP-2549 permits clients to serve stale responses if errors occur while
    /// re-fetching (for example, network issues or server downtime). When this
    /// is enabled the client retains expired entries so it can fall back to the
    /// last known response instead of surfacing the transport or server error.
    /// A successful re-fetch always overwrites the stale entry.
    pub serve_stale_on_error: bool,
}

impl Default for ClientCacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_ttl: Duration::ZERO,
            max_ttl: MAX_CLIENT_CACHE_TTL,
            private_partition: None,
            max_entries: 512,
            serve_stale_on_error: true,
        }
    }
}

impl ClientCacheConfig {
    /// Returns a configuration that disables all cache reads and writes.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    /// Sets the TTL used when a response omits `ttlMs`.
    pub fn with_default_ttl(mut self, default_ttl: Duration) -> Self {
        self.default_ttl = default_ttl;
        self
    }

    /// Sets the maximum TTL the client will honour.
    pub fn with_max_ttl(mut self, max_ttl: Duration) -> Self {
        self.max_ttl = max_ttl;
        self
    }

    /// Sets the stable partition for private responses.
    pub fn with_private_partition(mut self, partition: impl Into<String>) -> Self {
        self.private_partition = Some(partition.into());
        self
    }

    /// Sets the maximum number of retained responses.
    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// Controls whether an expired response may be served when a re-fetch fails.
    pub fn with_serve_stale_on_error(mut self, serve_stale_on_error: bool) -> Self {
        self.serve_stale_on_error = serve_stale_on_error;
        self
    }
}

/// A cached response whose `ttlMs` can be rewritten when it is served.
pub(crate) trait RemainingTtl {
    /// Replaces a server-provided `ttlMs` with `remaining`; leaves an absent one absent.
    fn set_remaining_ttl(&mut self, remaining: Duration);
}

impl RemainingTtl for ServerResult {
    fn set_remaining_ttl(&mut self, remaining: Duration) {
        let remaining_ms = u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
        match self {
            ServerResult::DiscoverResult(crate::model::DiscoverResult { ttl_ms, .. })
            | ServerResult::ListToolsResult(crate::model::ListToolsResult {
                ttl_ms: Some(ttl_ms),
                ..
            })
            | ServerResult::ListPromptsResult(crate::model::ListPromptsResult {
                ttl_ms: Some(ttl_ms),
                ..
            })
            | ServerResult::ListResourcesResult(crate::model::ListResourcesResult {
                ttl_ms: Some(ttl_ms),
                ..
            })
            | ServerResult::ListResourceTemplatesResult(
                crate::model::ListResourceTemplatesResult {
                    ttl_ms: Some(ttl_ms),
                    ..
                },
            )
            | ServerResult::ListSkillsResult(crate::model::ListSkillsResult {
                ttl_ms: Some(ttl_ms),
                ..
            })
            | ServerResult::ReadResourceResult(crate::model::ReadResourceResult {
                ttl_ms: Some(ttl_ms),
                ..
            }) => *ttl_ms = remaining_ms,
            _ => {}
        }
    }
}

#[derive(Default)]
struct FastBuildHasher;

struct FastHasher(u64);

const FAST_HASH_K: u64 = 0x517c_c1b7_2722_0a95;

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_ne_bytes(chunk.try_into().expect("8-byte chunk"));
            h = (h.rotate_left(5) ^ word).wrapping_mul(FAST_HASH_K);
        }
        for &b in chunks.remainder() {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(FAST_HASH_K);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(FAST_HASH_K);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(FAST_HASH_K);
    }
}

impl BuildHasher for FastBuildHasher {
    type Hasher = FastHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FastHasher(0)
    }
}

#[derive(Debug, Clone)]
struct CachedPeerResponse<T> {
    value: T,
    expires_at: Instant,
    seq: u64,
}

impl<T: Clone + RemainingTtl> CachedPeerResponse<T> {
    fn fresh_value(&self, now: Instant) -> T {
        let mut value = self.value.clone();
        value.set_remaining_ttl(self.expires_at.saturating_duration_since(now));
        value
    }

    fn stale_value(&self) -> T {
        let mut value = self.value.clone();
        value.set_remaining_ttl(Duration::ZERO);
        value
    }
}

/// Per-scope response map supporting zero-allocation `&str` lookups, deadline-driven
/// expiry (`O(1)` fast check + `O(log N)` per expired entry), and `O(1)` FIFO eviction.
struct ScopeCache<T> {
    entries: HashMap<String, CachedPeerResponse<T>, FastBuildHasher>,
    by_seq: HashMap<u64, String, FastBuildHasher>,
    expiry_heap: BinaryHeap<Reverse<(Instant, u64)>>,
    next_expiry: Option<Instant>,
    insertion_order: VecDeque<u64>,
    next_seq: u64,
}

impl<T> fmt::Debug for ScopeCache<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeCache")
            .field("len", &self.entries.len())
            .finish()
    }
}

impl<T> Default for ScopeCache<T> {
    fn default() -> Self {
        Self {
            entries: HashMap::default(),
            by_seq: HashMap::default(),
            expiry_heap: BinaryHeap::new(),
            next_expiry: None,
            insertion_order: VecDeque::new(),
            next_seq: 0,
        }
    }
}

impl<T> ScopeCache<T> {
    #[inline]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    #[inline]
    fn get(&self, key: &str) -> Option<&CachedPeerResponse<T>> {
        self.entries.get(key)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.by_seq.clear();
        self.expiry_heap.clear();
        self.next_expiry = None;
        self.insertion_order.clear();
    }

    fn remove(&mut self, key: &str) -> Option<CachedPeerResponse<T>> {
        let removed = self.entries.remove(key)?;
        self.by_seq.remove(&removed.seq);
        Some(removed)
    }

    fn insert(&mut self, key: String, value: T, expires_at: Instant) {
        if let Some(prev) = self.entries.remove(&key) {
            self.by_seq.remove(&prev.seq);
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.by_seq.insert(seq, key.clone());
        self.entries.insert(
            key,
            CachedPeerResponse {
                value,
                expires_at,
                seq,
            },
        );
        self.expiry_heap.push(Reverse((expires_at, seq)));
        self.next_expiry = Some(
            self.next_expiry
                .map_or(expires_at, |cur| cur.min(expires_at)),
        );
        self.insertion_order.push_back(seq);
        self.compact_if_needed();
    }

    fn evict_expired(&mut self, now: Instant) {
        if self.next_expiry.is_none_or(|deadline| now < deadline) {
            return;
        }
        while let Some(&Reverse((exp, seq))) = self.expiry_heap.peek() {
            if exp > now {
                self.next_expiry = Some(exp);
                return;
            }
            self.expiry_heap.pop();
            if let Some(key) = self.by_seq.get(&seq)
                && self
                    .entries
                    .get(key)
                    .is_some_and(|entry| entry.expires_at <= now)
                && let Some(key) = self.by_seq.remove(&seq)
            {
                self.entries.remove(&key);
            }
        }
        self.next_expiry = None;
    }

    #[inline]
    fn oldest_seq(&self) -> Option<u64> {
        self.insertion_order.front().copied()
    }

    fn evict_oldest(&mut self) -> bool {
        while let Some(seq) = self.insertion_order.pop_front() {
            if let Some(key) = self.by_seq.remove(&seq) {
                self.entries.remove(&key);
                return true;
            }
        }
        false
    }

    fn retain(&mut self, mut predicate: impl FnMut(&str) -> bool) {
        self.entries.retain(|key, _| predicate(key));
        self.by_seq.retain(|_, key| predicate(key));
        self.compact_force();
    }

    fn compact_if_needed(&mut self) {
        let limit = self.entries.len().saturating_mul(2).max(64);
        if self.expiry_heap.len() > limit || self.insertion_order.len() > limit {
            self.compact_force();
        }
    }

    fn compact_force(&mut self) {
        if self.entries.is_empty() {
            self.expiry_heap.clear();
            self.next_expiry = None;
            self.insertion_order.clear();
            return;
        }
        self.expiry_heap.clear();
        self.insertion_order.clear();
        self.next_expiry = None;
        self.expiry_heap.reserve(self.entries.len());
        self.insertion_order.reserve(self.entries.len());
        for entry in self.entries.values() {
            self.expiry_heap
                .push(Reverse((entry.expires_at, entry.seq)));
            self.next_expiry = Some(
                self.next_expiry
                    .map_or(entry.expires_at, |cur| cur.min(entry.expires_at)),
            );
            self.insertion_order.push_back(entry.seq);
        }
        self.insertion_order.make_contiguous().sort_unstable();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheGeneration(u64);

#[derive(Debug)]
pub(crate) struct PeerResponseCacheState<R: ServiceRole> {
    public: ScopeCache<R::PeerResp>,
    private: ScopeCache<R::PeerResp>,
    config: ClientCacheConfig,
    generation: u64,
}

impl<R: ServiceRole> Default for PeerResponseCacheState<R> {
    fn default() -> Self {
        Self {
            public: ScopeCache::default(),
            private: ScopeCache::default(),
            config: ClientCacheConfig::default(),
            generation: 0,
        }
    }
}

impl<R: ServiceRole> PeerResponseCacheState<R> {
    fn total_len(&self) -> usize {
        self.public.len() + self.private.len()
    }

    fn evict_expired(&mut self, now: Instant) {
        self.public.evict_expired(now);
        self.private.evict_expired(now);
    }

    fn evict_oldest(&mut self) -> bool {
        match (self.public.oldest_seq(), self.private.oldest_seq()) {
            (Some(pub_seq), Some(priv_seq)) => {
                if pub_seq <= priv_seq {
                    self.public.evict_oldest()
                } else {
                    self.private.evict_oldest()
                }
            }
            (Some(_), None) => self.public.evict_oldest(),
            (None, Some(_)) => self.private.evict_oldest(),
            (None, None) => false,
        }
    }

    fn trim_to_limit(&mut self) {
        while self.config.max_entries > 0 && self.total_len() > self.config.max_entries {
            if !self.evict_oldest() {
                break;
            }
        }
    }

    fn scope_cache(&self, scope: CacheScope) -> &ScopeCache<R::PeerResp> {
        match scope {
            CacheScope::Public => &self.public,
            CacheScope::Private => &self.private,
        }
    }

    fn scope_cache_mut(&mut self, scope: CacheScope) -> &mut ScopeCache<R::PeerResp> {
        match scope {
            CacheScope::Public => &mut self.public,
            CacheScope::Private => &mut self.private,
        }
    }
}

pub(crate) type PeerResponseCache<R> = Arc<tokio::sync::RwLock<PeerResponseCacheState<R>>>;

impl<R: ServiceRole> Peer<R> {
    /// Captures the cache generation before a request crosses the transport.
    ///
    /// Any configuration change, explicit clear, or notification invalidation
    /// advances the generation. A response from an older generation is not
    /// written back, preventing an in-flight stale response from undoing an
    /// invalidation.
    pub(crate) async fn capture_response_cache_generation(&self) -> CacheGeneration {
        // Fast path: acquire the read lock synchronously without polling a
        // semaphore future when no writer is holding the lock.
        let guard = match self.response_cache.try_read() {
            Ok(guard) => guard,
            Err(_) => self.response_cache.read().await,
        };
        CacheGeneration(guard.generation)
    }

    /// Returns a fresh cached response, preferring the current private partition
    /// before the public partition. Its `ttlMs` is the time left until expiry.
    ///
    /// Expired entries are removed on access unless `serve_stale_on_error` is
    /// enabled, in which case they are retained so a later re-fetch failure can
    /// fall back to them via [`Peer::stale_cached_response`].
    pub(crate) async fn cached_response(&self, logical_key: &str) -> Option<R::PeerResp>
    where
        R::PeerResp: RemainingTtl,
    {
        let cache = match self.response_cache.try_read() {
            Ok(guard) => guard,
            Err(_) => self.response_cache.read().await,
        };
        let now = Instant::now();
        let (response, expired_scopes) = Self::lookup_cached_response(&cache, logical_key, now);
        if expired_scopes.is_empty() {
            return response.map(|entry| entry.fresh_value(now));
        }
        drop(cache);

        // Recheck after acquiring the write lock. A concurrent request may
        // have replaced an expired entry or changed the active partition.
        let mut cache = self.response_cache.write().await;
        let now = Instant::now();
        let (response, expired_scopes) = Self::lookup_cached_response(&cache, logical_key, now);
        let response = response.map(|entry| entry.fresh_value(now));
        for scope in expired_scopes {
            cache.scope_cache_mut(scope).remove(logical_key);
        }
        response
    }

    fn lookup_cached_response<'a>(
        cache: &'a PeerResponseCacheState<R>,
        logical_key: &str,
        now: Instant,
    ) -> (Option<&'a CachedPeerResponse<R::PeerResp>>, Vec<CacheScope>) {
        let mut expired_scopes = Vec::new();
        if !cache.config.enabled {
            return (None, expired_scopes);
        }

        for scope in [CacheScope::Private, CacheScope::Public] {
            if let Some(entry) = cache.scope_cache(scope).get(logical_key) {
                if entry.expires_at > now {
                    return (Some(entry), expired_scopes);
                }
                if !cache.config.serve_stale_on_error {
                    expired_scopes.push(scope);
                }
            }
        }
        (None, expired_scopes)
    }

    /// Returns a cached response ignoring its TTL, for use as a fallback when a
    /// re-fetch fails (SEP-2549 permits serving stale responses on error). Its
    /// `ttlMs` is zero.
    ///
    /// Returns `None` when the cache is disabled or `serve_stale_on_error` is
    /// turned off. The private partition is preferred over the public one. The
    /// entry is left in place so repeated failures keep serving it until a
    /// successful re-fetch overwrites it or a notification invalidates it.
    pub(crate) async fn stale_cached_response(&self, logical_key: &str) -> Option<R::PeerResp>
    where
        R::PeerResp: RemainingTtl,
    {
        let cache = match self.response_cache.try_read() {
            Ok(guard) => guard,
            Err(_) => self.response_cache.read().await,
        };
        if !cache.config.enabled || !cache.config.serve_stale_on_error {
            return None;
        }

        if let Some(entry) = cache.private.get(logical_key) {
            return Some(entry.stale_value());
        }

        if let Some(entry) = cache.public.get(logical_key) {
            return Some(entry.stale_value());
        }
        None
    }

    /// Stores a response when the configured effective TTL is positive.
    ///
    /// Missing `cacheScope` is treated as private. This is deliberately more
    /// conservative than the model's backwards-compatible wire default and
    /// prevents an older or malformed server response from becoming shareable.
    pub(crate) async fn cache_response_with_generation(
        &self,
        logical_key: String,
        value: R::PeerResp,
        ttl_ms: Option<u64>,
        cache_scope: Option<CacheScope>,
        generation: CacheGeneration,
    ) {
        let now = Instant::now();
        let mut cache = self.response_cache.write().await;
        if !cache.config.enabled || generation.0 != cache.generation {
            return;
        }

        let requested_ttl = ttl_ms
            .map(Duration::from_millis)
            .unwrap_or(cache.config.default_ttl);
        let ttl = requested_ttl.min(cache.config.max_ttl);
        if ttl.is_zero() {
            return;
        }
        let Some(expires_at) = now.checked_add(ttl) else {
            return;
        };
        let scope = cache_scope.unwrap_or(CacheScope::Private);

        if !cache.config.serve_stale_on_error {
            cache.evict_expired(now);
        }
        match scope {
            CacheScope::Public => {
                cache.private.remove(&logical_key);
            }
            CacheScope::Private => {
                cache.public.remove(&logical_key);
            }
        }

        if cache.config.max_entries > 0
            && !cache.scope_cache(scope).contains_key(&logical_key)
            && cache.total_len() >= cache.config.max_entries
        {
            cache.evict_oldest();
        }

        cache
            .scope_cache_mut(scope)
            .insert(logical_key, value, expires_at);
    }

    #[cfg(test)]
    pub(crate) async fn cache_response(
        &self,
        logical_key: String,
        value: R::PeerResp,
        ttl_ms: Option<u64>,
        cache_scope: Option<CacheScope>,
    ) {
        let generation = self.capture_response_cache_generation().await;
        self.cache_response_with_generation(logical_key, value, ttl_ms, cache_scope, generation)
            .await;
    }

    /// Removes the exact cached entry (across private and public partitions)
    /// for `logical_key` without affecting sibling keys or unrelated in-flight
    /// cache writes.
    pub(crate) async fn invalidate_cached_response(&self, logical_key: &str) {
        let mut cache = self.response_cache.write().await;
        cache.private.remove(logical_key);
        cache.public.remove(logical_key);
    }

    pub(crate) async fn invalidate_cached_responses(&self, prefix: &str) {
        let mut cache = self.response_cache.write().await;
        cache.generation = cache.generation.wrapping_add(1);
        let keep = |key: &str| !key.starts_with(prefix);
        cache.private.retain(keep);
        cache.public.retain(keep);
    }
}

impl Peer<RoleClient> {
    /// Replaces the response-cache configuration.
    ///
    /// Changing the private partition invalidates private entries from the old
    /// authorization context. Disabling the cache clears every entry. Any
    /// configuration change also suppresses writes from requests that were
    /// already in flight under the previous configuration.
    pub async fn set_response_cache_config(&self, config: ClientCacheConfig) {
        let mut cache = self.response_cache.write().await;
        let config_changed = cache.config != config;
        let partition_changed = cache.config.private_partition != config.private_partition;
        let ttl_policy_changed = cache.config.default_ttl != config.default_ttl
            || cache.config.max_ttl != config.max_ttl;
        cache.config = config;
        if config_changed {
            cache.generation = cache.generation.wrapping_add(1);
        }
        if !cache.config.enabled || ttl_policy_changed {
            cache.public.clear();
            cache.private.clear();
        } else if partition_changed {
            cache.private.clear();
        }
        cache.trim_to_limit();
    }

    /// Returns a snapshot of the active response-cache configuration.
    pub async fn response_cache_config(&self) -> ClientCacheConfig {
        self.response_cache.read().await.config.clone()
    }

    /// Clears every cached client response without changing the configuration.
    pub async fn clear_response_cache(&self) {
        let mut cache = self.response_cache.write().await;
        cache.generation = cache.generation.wrapping_add(1);
        cache.public.clear();
        cache.private.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_cache_evicts_oldest_across_overwrites_and_bounds_heaps() {
        let mut map: ScopeCache<u32> = ScopeCache::default();
        let far = Instant::now() + Duration::from_secs(60);
        map.insert("a".to_string(), 1, far);
        map.insert("b".to_string(), 2, far);
        // Overwriting "a" must refresh its insertion order past "b".
        map.insert("a".to_string(), 10, far);

        assert!(map.evict_oldest());
        assert!(map.get("b").is_none());
        assert_eq!(map.get("a").map(|e| e.value), Some(10));

        // Repeated overwrites of one key must keep heap memory bounded.
        for i in 0..500u32 {
            map.insert("a".to_string(), i, far);
        }
        assert_eq!(map.len(), 1);
        assert!(
            map.expiry_heap.len() <= 64,
            "expiry_heap grew to {}",
            map.expiry_heap.len()
        );
        assert!(
            map.insertion_order.len() <= 64,
            "insertion_order grew to {}",
            map.insertion_order.len()
        );
    }

    #[test]
    fn scope_cache_evicts_only_expired_entries_and_respects_overwrite() {
        let mut map: ScopeCache<u32> = ScopeCache::default();
        let now = Instant::now();
        map.insert("short".to_string(), 1, now + Duration::from_millis(5));
        map.insert("overwritten".to_string(), 2, now + Duration::from_millis(5));
        map.insert("overwritten".to_string(), 3, now + Duration::from_secs(60));
        map.insert("long".to_string(), 4, now + Duration::from_secs(60));

        map.evict_expired(now + Duration::from_millis(10));
        assert!(map.get("short").is_none());
        assert_eq!(map.get("overwritten").map(|e| e.value), Some(3));
        assert_eq!(map.get("long").map(|e| e.value), Some(4));
    }
}
