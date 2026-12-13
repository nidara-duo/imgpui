//! Memory-bounded LRU image cache (`ImageCache<D>`) and `LoadCoordinator` with
//! per-window generation tokens + refcounted global in-flight deduplication
//! (`REQ-ARCH-007..008`, `REQ-CORE-016..021`, `AC-ARCH-003`, `AC-CORE-006..007`).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;

use crate::config::PreloadMode;
use crate::decode::{DecodeCacheParams, DecodedImage};

/// Opaque window identifier for per-window generation tracking (`REQ-ARCH-007`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

/// Cache lookup key including `decode_params` (`svg_target_dim`, `color_policy`)
/// so monitor resolution changes cleanly invalidate stale SVG rasters (`REQ-CORE-017`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub canonical_path: PathBuf,
    pub file_size: u64,
    pub modified_ns: Option<i128>,
    pub decode_params: DecodeCacheParams,
}

/// Cached decoded image paired with an optional background-prepared display-ready payload
/// (`REQ-CORE-018..019`, `REQ-VIEW-016`).
#[derive(Debug, Clone)]
pub struct CachedImage<D = ()> {
    pub decoded: Arc<DecodedImage>,
    pub display_ready: Option<D>,
    pub display_ready_bytes: usize,
}

impl<D> CachedImage<D> {
    pub fn from_decoded(decoded: Arc<DecodedImage>) -> Self {
        Self {
            decoded,
            display_ready: None,
            display_ready_bytes: 0,
        }
    }

    pub fn with_display_ready(
        decoded: Arc<DecodedImage>,
        display_ready: D,
        display_ready_bytes: usize,
    ) -> Self {
        Self {
            decoded,
            display_ready: Some(display_ready),
            display_ready_bytes,
        }
    }

    pub fn total_cost_bytes(&self) -> usize {
        self.decoded
            .content
            .estimated_ram_bytes()
            .saturating_add(self.display_ready_bytes)
            .max(1024)
    }
}

/// Memory-bounded LRU cache enforcing strict `cost > max_bytes` non-caching (`REQ-CORE-018`).
#[derive(Debug)]
pub struct ImageCache<D = ()> {
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<CacheKey, (CachedImage<D>, usize)>,
    /// Front = least recently used, Back = most recently used.
    lru: VecDeque<CacheKey>,
}

impl<D> ImageCache<D> {
    pub fn new(mode: PreloadMode) -> Self {
        Self::with_max_bytes(mode.max_cache_bytes())
    }

    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            total_bytes: 0,
            entries: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru.clear();
        self.total_bytes = 0;
    }

    /// Updates budget when `PreloadMode` changes (`REQ-CFG-004`).
    pub fn set_mode(&mut self, mode: PreloadMode) {
        self.set_max_bytes(mode.max_cache_bytes());
    }

    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        if max_bytes == 0 {
            self.clear();
            return;
        }
        self.evict_until(0);
    }

    /// Header-based pre-decode preload check (`REQ-CORE-019`):
    /// skips neighbor if `width * height * 4 * frame_count.max(1) > max_bytes / 2`.
    pub fn should_skip_preload_estimated(
        &self,
        width: u32,
        height: u32,
        frame_count: usize,
    ) -> bool {
        if self.max_bytes == 0 {
            return true;
        }
        let est = u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(4)
            .saturating_mul(frame_count.max(1) as u64);
        est > (self.max_bytes / 2) as u64
    }

    /// Conservative fallback when header dimensions cannot be probed (`REQ-CORE-019`).
    pub fn should_skip_preload_fallback(&self, file_size_bytes: u64) -> bool {
        self.max_bytes == 0 || file_size_bytes > (self.max_bytes / 4) as u64
    }

    pub fn contains(&self, key: &CacheKey) -> bool {
        self.entries.contains_key(key)
    }

    /// Retrieves a cached entry reference and marks it most-recently-used.
    pub fn get(&mut self, key: &CacheKey) -> Option<&CachedImage<D>> {
        if !self.entries.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.entries.get(key).map(|(entry, _)| entry)
    }

    /// Inserts `entry` under `key`.
    ///
    /// Strict non-caching rule (`REQ-CORE-018`): if `!entry.decoded.content.is_cacheable()` or
    /// `cost_bytes > self.max_bytes`, returns `false` immediately WITHOUT evicting
    /// existing cached items and WITHOUT infinite-looping.
    pub fn insert(&mut self, key: CacheKey, entry: CachedImage<D>) -> bool {
        if self.max_bytes == 0 || !entry.decoded.content.is_cacheable() {
            return false;
        }
        let cost = entry.total_cost_bytes();
        if cost > self.max_bytes {
            return false;
        }

        if let Some((_, old_cost)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_cost);
            self.lru.retain(|k| k != &key);
        }

        self.evict_until(cost);

        self.entries.insert(key.clone(), (entry, cost));
        self.lru.push_back(key);
        self.total_bytes = self.total_bytes.saturating_add(cost);
        true
    }

    fn touch(&mut self, key: &CacheKey) {
        self.lru.retain(|k| k != key);
        self.lru.push_back(key.clone());
    }

    fn evict_until(&mut self, incoming_cost: usize) {
        while self.total_bytes.saturating_add(incoming_cost) > self.max_bytes {
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if let Some((_, old_cost)) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(old_cost);
            }
        }
    }
}

impl ImageCache<()> {
    pub fn insert_decoded(&mut self, key: CacheKey, decoded: Arc<DecodedImage>) -> bool {
        self.insert(key, CachedImage::from_decoded(decoded))
    }
}

#[derive(Debug)]
struct InFlightEntry {
    waiters: usize,
    cancel: Arc<AtomicBool>,
}

/// RAII subscription handle for an active in-flight decode (`REQ-ARCH-007`, `REQ-CORE-020`).
///
/// Dropping a subscription decrements `waiters`. The shared decode cancellation token
/// is triggered ONLY when the last waiter drops (`waiters == 0`).
#[derive(Debug)]
pub struct DecodeSubscription {
    key: CacheKey,
    in_flight: Arc<Mutex<HashMap<CacheKey, InFlightEntry>>>,
    active: bool,
}

impl Drop for DecodeSubscription {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut map = self.in_flight.lock();
        if let Some(entry) = map.get_mut(&self.key) {
            entry.waiters = entry.waiters.saturating_sub(1);
            if entry.waiters == 0 {
                entry.cancel.store(true, Ordering::Release);
                map.remove(&self.key);
            }
        }
    }
}

/// Returned when registering a window load or preload job with `LoadCoordinator`.
#[derive(Debug)]
pub struct LoadTicket {
    pub generation: u64,
    /// `true` iff this caller created the global in-flight entry and must run the decode task.
    pub is_leader: bool,
    pub cancel_token: Arc<AtomicBool>,
    pub subscription: DecodeSubscription,
}

/// Coordinates per-window generation tokens and global refcounted in-flight decode deduplication
/// (`REQ-ARCH-007`, `REQ-CORE-020`, `AC-ARCH-003`, `AC-CORE-007`).
#[derive(Debug, Default)]
pub struct LoadCoordinator {
    window_generations: Mutex<HashMap<WindowId, u64>>,
    in_flight: Arc<Mutex<HashMap<CacheKey, InFlightEntry>>>,
}

impl LoadCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Advances `window`'s generation token and subscribes to the global in-flight entry for `key`.
    pub fn begin_window_load(&self, window: WindowId, key: CacheKey) -> LoadTicket {
        let generation = {
            let mut gens = self.window_generations.lock();
            let gen_ref = gens.entry(window).or_insert(0);
            *gen_ref = gen_ref.saturating_add(1);
            *gen_ref
        };
        let (is_leader, cancel_token, subscription) = self.subscribe_job(key);
        LoadTicket {
            generation,
            is_leader,
            cancel_token,
            subscription,
        }
    }

    /// Subscribes a background preloader to `key` without mutating any window's generation.
    pub fn begin_preload(&self, key: CacheKey) -> (bool, Arc<AtomicBool>, DecodeSubscription) {
        self.subscribe_job(key)
    }

    fn subscribe_job(&self, key: CacheKey) -> (bool, Arc<AtomicBool>, DecodeSubscription) {
        let mut map = self.in_flight.lock();
        let (is_leader, cancel_token) = if let Some(existing) = map.get_mut(&key) {
            existing.waiters = existing.waiters.saturating_add(1);
            (false, Arc::clone(&existing.cancel))
        } else {
            let cancel = Arc::new(AtomicBool::new(false));
            map.insert(
                key.clone(),
                InFlightEntry {
                    waiters: 1,
                    cancel: Arc::clone(&cancel),
                },
            );
            (true, cancel)
        };

        let subscription = DecodeSubscription {
            key,
            in_flight: Arc::clone(&self.in_flight),
            active: true,
        };
        (is_leader, cancel_token, subscription)
    }

    pub fn current_generation(&self, window: WindowId) -> u64 {
        self.window_generations
            .lock()
            .get(&window)
            .copied()
            .unwrap_or(0)
    }

    /// Returns `true` iff `generation` is still the latest requested load for `window`.
    pub fn is_current(&self, window: WindowId, generation: u64) -> bool {
        generation > 0 && self.current_generation(window) == generation
    }

    /// Removes `key` from `in_flight` once the decode finishes cleanly.
    pub fn complete_job(&self, key: &CacheKey) {
        self.in_flight.lock().remove(key);
    }

    /// Cleans up generation tracking when a window closes.
    pub fn remove_window(&self, window: WindowId) {
        self.window_generations.lock().remove(&window);
    }

    pub fn in_flight_waiters(&self, key: &CacheKey) -> usize {
        self.in_flight.lock().get(key).map_or(0, |e| e.waiters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{ColorPolicy, ImageContent, ImageSource, StaticFrame};

    fn make_image(bytes: usize) -> Arc<DecodedImage> {
        let pixels = vec![0u8; bytes];
        Arc::new(DecodedImage {
            source: ImageSource::File(PathBuf::from("a.png")),
            base_size: (16, 16),
            intrinsic_size: None,
            has_alpha: true,
            content: ImageContent::Static(StaticFrame::from_rgba8(16, 16, pixels)),
            format_name: "PNG",
            mime_type: "image/png".into(),
            file_size: bytes as u64,
            decode_params: DecodeCacheParams::default(),
        })
    }

    fn make_key(name: &str, mtime: i128, svg_dim: Option<u32>) -> CacheKey {
        CacheKey {
            canonical_path: PathBuf::from(name),
            file_size: 100,
            modified_ns: Some(mtime),
            decode_params: DecodeCacheParams {
                svg_target_dim: svg_dim,
                color_policy: ColorPolicy::Disabled,
            },
        }
    }

    #[test]
    fn ac_core_006_oversized_entry_does_not_evict_existing_cache_or_loop() {
        let mut cache = ImageCache::with_max_bytes(10_000);
        let k1 = make_key("small.png", 1, None);
        assert!(cache.insert_decoded(k1.clone(), make_image(4_000)));
        assert_eq!(cache.len(), 1);

        // Oversized entry (20_000 > 10_000) MUST NOT evict `small.png` and MUST return false!
        let k_big = make_key("huge_anim.gif", 1, None);
        assert!(!cache.insert_decoded(k_big.clone(), make_image(20_000)));
        assert_eq!(cache.len(), 1);
        assert!(cache.contains(&k1));
        assert!(!cache.contains(&k_big));
    }

    #[test]
    fn ac_core_006_lru_display_ready_cost_and_header_preload_skip() {
        let mut cache: ImageCache<Vec<u8>> = ImageCache::with_max_bytes(10_000);
        let k1 = make_key("a.png", 1, None);
        let k2 = make_key("b.png", 1, None);
        let k3 = make_key("c.png", 1, None);

        // 2_500 RGBA + 2_500 display_ready = 5_000 cost each.
        assert!(cache.insert(
            k1.clone(),
            CachedImage::with_display_ready(make_image(2_500), vec![0u8; 2_500], 2_500)
        ));
        assert_eq!(cache.total_bytes(), 5_000);

        assert!(cache.insert(
            k2.clone(),
            CachedImage::with_display_ready(make_image(2_500), vec![0u8; 2_500], 2_500)
        ));
        assert_eq!(cache.total_bytes(), 10_000);

        // Touch k1 so k2 becomes least recently used.
        assert!(cache.get(&k1).is_some());

        // Inserting k3 (5_000) must evict k2, keeping k1 and k3.
        assert!(cache.insert(
            k3.clone(),
            CachedImage::with_display_ready(make_image(2_500), vec![0u8; 2_500], 2_500)
        ));
        assert!(cache.contains(&k1));
        assert!(!cache.contains(&k2));
        assert!(cache.contains(&k3));

        // CacheKey misses when mtime OR svg_target_dim changes.
        let svg_1080 = make_key("icon.svg", 10, Some(1080));
        let svg_4k = make_key("icon.svg", 10, Some(3840));
        let svg_modified = make_key("icon.svg", 20, Some(1080));
        assert_ne!(svg_1080, svg_4k);
        assert_ne!(svg_1080, svg_modified);

        // Preload skip checks header `w * h * 4 * frames > max_bytes / 2` (5_000 B here).
        // 36 * 36 * 4 = 5_184 > 5_000 -> skip; 35 * 35 * 4 = 4_900 <= 5_000 -> allow.
        assert!(cache.should_skip_preload_estimated(36, 36, 1));
        assert!(!cache.should_skip_preload_estimated(35, 35, 1));
        // Multi-frame APNG: 20 * 20 * 4 * 4 = 6_400 > 5_000 -> skip.
        assert!(cache.should_skip_preload_estimated(20, 20, 4));
    }

    #[test]
    fn ac_arch_003_and_ac_core_007_per_window_generations_and_refcounted_dedup() {
        let coord = LoadCoordinator::new();
        let w1 = WindowId(1);
        let w2 = WindowId(2);

        // 10 rapid sequential requests on Window 1 resolve strictly to generation 10.
        let mut tickets = Vec::new();
        for i in 0..10 {
            tickets.push(coord.begin_window_load(w1, make_key(&format!("img_{i}.png"), 1, None)));
        }
        assert_eq!(coord.current_generation(w1), 10);
        for g in [5, 1, 9, 3, 8, 2, 7, 4, 6] {
            assert!(!coord.is_current(w1, g));
        }
        assert!(coord.is_current(w1, tickets[9].generation));
        drop(tickets);

        // Multi-window deduplication on shared CacheKey:
        let shared = make_key("shared.png", 42, None);
        let t_w1 = coord.begin_window_load(w1, shared.clone());
        assert!(t_w1.is_leader);
        assert_eq!(coord.in_flight_waiters(&shared), 1);

        let t_w2 = coord.begin_window_load(w2, shared.clone());
        assert!(!t_w2.is_leader);
        assert_eq!(coord.in_flight_waiters(&shared), 2);

        // Window 1 navigates away and drops its subscription -> MUST NOT cancel Window 2's decode!
        let _t_w1_next = coord.begin_window_load(w1, make_key("other.png", 1, None));
        drop(t_w1);
        assert_eq!(coord.in_flight_waiters(&shared), 1);
        assert!(!t_w2.cancel_token.load(Ordering::Acquire));

        // Window 2 cancels/drops -> waiters reaches 0 -> cancellation token fires!
        let cancel_ref = Arc::clone(&t_w2.cancel_token);
        drop(t_w2);
        assert_eq!(coord.in_flight_waiters(&shared), 0);
        assert!(cancel_ref.load(Ordering::Acquire));
    }
}
