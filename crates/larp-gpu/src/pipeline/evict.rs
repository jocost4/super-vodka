//! O(1) Clock (second-chance) runtime eviction of cold graphics/mesh PSOs.
//!
//! Boot-time caps (`LARP_LAZY_PIPELINES=1`, `LARP_PSO_REPLAY_CAP=6000`) keep
//! startup memory lean, while long play sessions can still accumulate tens of
//! thousands of live driver `ID3D12PipelineState` objects across regions. This
//! module tracks evictable non-compute, non-cull, non-bake graphics/mesh PSOs
//! behind a `ResidentPso` slot. When live evictable PSOs exceed
//! `LARP_PSO_EVICT_MAX` (default `8000`; `0`/`off` disables), incremental
//! sweeps evict cold entries idle for at least `LARP_PSO_EVICT_COLD_FRAMES`
//! (default `180` frames), keeping the cached blob on disk and the root
//! signature live for fast reload on demand.
//!
//! Evicted `Arc<PsoHandle>` instances are always collected into a local `Vec`
//! and dropped strictly outside the Clock ring mutex so COM destruction never
//! stalls registration or concurrent sweeps.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use windows::Win32::Graphics::Direct3D12::ID3D12PipelineState;
use windows::core::{IUnknown, Interface};

use super::host::GraphicsState;

const DEFAULT_MAX_LIVE: usize = 8_000;
const DEFAULT_COLD_FRAMES: u64 = 180;
const MAX_SCAN_PER_SWEEP: usize = 256;
const MAX_EVICT_PER_SWEEP: usize = 64;

/// A live driver pipeline state object paired with its pre-cast `IUnknown`
/// handle so `State::bind` keeps avoiding per-bind COM `QueryInterface`.
#[derive(Clone)]
pub(crate) struct PsoHandle {
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) unk: Option<IUnknown>,
    pub(crate) raw: usize,
}

// SAFETY: D3D12 pipeline state COM objects are free-threaded.
unsafe impl Send for PsoHandle {}
// SAFETY: as above.
unsafe impl Sync for PsoHandle {}

impl PsoHandle {
    pub(crate) fn new(pso: ID3D12PipelineState, unk: Option<IUnknown>) -> Self {
        let raw = pso.as_raw() as usize;
        Self { pso, unk, raw }
    }
}

/// Lightweight recipe needed to recreate only the `ID3D12PipelineState` when
/// an evicted cold graphics/mesh PSO is drawn again.
pub(crate) struct PsoReloader {
    pub(crate) graphics: Arc<GraphicsState>,
    pub(crate) blob_name: Box<str>,
    pub(crate) sample_mask: u32,
    pub(crate) depth_bounds: bool,
    pub(crate) zero_gs_rect: bool,
    pub(crate) use_rect_gs: bool,
}

/// Generic Clock-managed slot storing an optional resident `Arc<T>`.
pub(crate) struct ClockSlot<T> {
    slot: RwLock<Option<Arc<T>>>,
    referenced: AtomicBool,
    last_frame: AtomicU64,
    in_ring: AtomicBool,
    evictable: bool,
}

impl<T> ClockSlot<T> {
    pub(crate) fn pinned(value: T) -> Arc<Self> {
        Arc::new(Self {
            slot: RwLock::new(Some(Arc::new(value))),
            referenced: AtomicBool::new(true),
            last_frame: AtomicU64::new(0),
            in_ring: AtomicBool::new(false),
            evictable: false,
        })
    }

    pub(crate) fn evictable(value: T, frame: u64) -> Arc<Self> {
        Arc::new(Self {
            slot: RwLock::new(Some(Arc::new(value))),
            referenced: AtomicBool::new(true),
            last_frame: AtomicU64::new(frame),
            in_ring: AtomicBool::new(false),
            evictable: true,
        })
    }

    /// Reads the resident handle if present and touches reference/frame bits
    /// only when they change (avoiding cache-line bouncing on hot PSOs).
    #[inline]
    pub(crate) fn get(&self, frame: u64) -> Option<Arc<T>> {
        let guard = self.slot.read().unwrap_or_else(|e| e.into_inner());
        let value = guard.as_ref().map(Arc::clone)?;
        if self.evictable {
            if !self.referenced.load(Relaxed) {
                self.referenced.store(true, Relaxed);
            }
            if self.last_frame.load(Relaxed) != frame {
                self.last_frame.store(frame, Relaxed);
            }
        }
        Some(value)
    }

    /// Installs a freshly reloaded handle if no racing thread already did so.
    /// Returns `(handle, inserted_new)`.
    pub(crate) fn install(&self, value: T, frame: u64) -> (Arc<T>, bool) {
        let mut guard = self.slot.write().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            if self.evictable {
                self.referenced.store(true, Relaxed);
                self.last_frame.store(frame, Relaxed);
            }
            return (Arc::clone(existing), false);
        }
        let arc = Arc::new(value);
        *guard = Some(Arc::clone(&arc));
        if self.evictable {
            self.referenced.store(true, Relaxed);
            self.last_frame.store(frame, Relaxed);
        }
        (arc, true)
    }

    fn take_if_cold(&self, current_frame: u64, cold_frames: u64) -> Option<Arc<T>> {
        if !self.evictable {
            return None;
        }
        if current_frame.saturating_sub(self.last_frame.load(Relaxed)) < cold_frames {
            return None;
        }
        if self.referenced.swap(false, Relaxed) {
            return None;
        }
        // Double-check age and ref bit under the write lock before releasing.
        let mut guard = self.slot.write().unwrap_or_else(|e| e.into_inner());
        if current_frame.saturating_sub(self.last_frame.load(Relaxed)) < cold_frames
            || self.referenced.load(Relaxed)
        {
            return None;
        }
        guard.take()
    }
}

pub(crate) type ResidentPso = ClockSlot<PsoHandle>;

struct RingState<T> {
    entries: Vec<Weak<ClockSlot<T>>>,
    hand: usize,
}

pub(crate) struct ClockRing<T> {
    state: Mutex<RingState<T>>,
    live: AtomicUsize,
    evicted: AtomicU64,
    reloaded: AtomicU64,
}

impl<T> ClockRing<T> {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(RingState {
                entries: Vec::new(),
                hand: 0,
            }),
            live: AtomicUsize::new(0),
            evicted: AtomicU64::new(0),
            reloaded: AtomicU64::new(0),
        }
    }

    pub(crate) fn register(&self, slot: &Arc<ClockSlot<T>>) {
        if !slot.evictable {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if slot.in_ring.swap(true, Relaxed) {
            return;
        }
        self.live.fetch_add(1, Relaxed);
        state.entries.push(Arc::downgrade(slot));
    }

    pub(crate) fn note_reloaded(&self) {
        self.reloaded.fetch_add(1, Relaxed);
    }

    pub(crate) fn stats(&self) -> (usize, u64, u64) {
        (
            self.live.load(Relaxed),
            self.evicted.load(Relaxed),
            self.reloaded.load(Relaxed),
        )
    }

    /// Bounded incremental Clock sweep. Uses a single atomic load fast path
    /// when under budget, and drops evicted `Arc<T>` outside the ring lock.
    pub(crate) fn maybe_evict(&self, current_frame: u64, budget: usize, cold_frames: u64) -> usize {
        if self.live.load(Relaxed) <= budget {
            return 0;
        }
        let target = budget * 15 / 16;
        let mut dropped: Vec<Arc<T>> = Vec::new();
        {
            let mut state = match self.state.try_lock() {
                Ok(g) => g,
                Err(_) => return 0,
            };
            let mut scanned = 0usize;
            while !state.entries.is_empty()
                && scanned < MAX_SCAN_PER_SWEEP
                && dropped.len() < MAX_EVICT_PER_SWEEP
                && self.live.load(Relaxed) > target
            {
                if state.hand >= state.entries.len() {
                    state.hand = 0;
                }
                let idx = state.hand;
                scanned += 1;
                let Some(slot) = state.entries[idx].upgrade() else {
                    state.entries.swap_remove(idx);
                    continue;
                };
                if let Some(handle) = slot.take_if_cold(current_frame, cold_frames) {
                    slot.in_ring.store(false, Relaxed);
                    state.entries.swap_remove(idx);
                    self.live.fetch_sub(1, Relaxed);
                    dropped.push(handle);
                } else {
                    state.hand = idx + 1;
                    if state.hand >= state.entries.len() {
                        state.hand = 0;
                    }
                }
            }
        }
        let count = dropped.len();
        if count > 0 {
            self.evicted.fetch_add(count as u64, Relaxed);
        }
        // Explicitly release COM handles outside the ring mutex.
        drop(dropped);
        count
    }
}

struct Config {
    max_live: Option<usize>,
    cold_frames: u64,
}

fn parse_max_live(raw: Option<&str>) -> Option<usize> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(DEFAULT_MAX_LIVE);
    };
    if matches!(val.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return None;
    }
    val.parse::<usize>().ok().filter(|&n| n > 0)
}

fn parse_cold_frames(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_COLD_FRAMES)
}

fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let max_live = parse_max_live(std::env::var("LARP_PSO_EVICT_MAX").ok().as_deref());
        let cold_frames = parse_cold_frames(std::env::var("LARP_PSO_EVICT_COLD_FRAMES").ok().as_deref());
        tracing::info!(
            max_live = ?max_live,
            cold_frames,
            "pipelines: Clock runtime eviction configured (LARP_PSO_EVICT_MAX, LARP_PSO_EVICT_COLD_FRAMES)"
        );
        Config { max_live, cold_frames }
    })
}

static CLOCK: ClockRing<PsoHandle> = ClockRing::new();

pub(crate) fn enabled() -> bool {
    config().max_live.is_some()
}

pub(crate) fn register(slot: &Arc<ResidentPso>) {
    if enabled() {
        CLOCK.register(slot);
    }
}

pub(crate) fn note_reloaded() {
    CLOCK.note_reloaded();
}

#[inline]
pub(crate) fn maybe_evict(frame: u64) {
    let Some(max_live) = config().max_live else {
        return;
    };
    let evicted = CLOCK.maybe_evict(frame, max_live, config().cold_frames);
    if evicted > 0 {
        let (live, total_evicted, total_reloaded) = CLOCK.stats();
        if total_evicted <= 64 || total_evicted.is_multiple_of(256) {
            tracing::info!(
                evicted,
                live_evictable = live,
                total_evicted,
                total_reloaded,
                "pipelines: evicted cold graphics PSOs"
            );
        }
    }
}

#[allow(dead_code)]
pub(crate) fn stats() -> (usize, u64, u64) {
    CLOCK.stats()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_evicts_cold_unreferenced_and_gives_second_chance() {
        let ring = ClockRing::<u32>::new();
        let a = ClockSlot::evictable(1, 0);
        let b = ClockSlot::evictable(2, 0);
        let c = ClockSlot::evictable(3, 0);
        ring.register(&a);
        ring.register(&b);
        ring.register(&c);
        assert_eq!(ring.stats().0, 3);

        // b and c are cold and unreferenced; a still has its second-chance bit.
        b.referenced.store(false, Relaxed);
        c.referenced.store(false, Relaxed);
        // target = 2 * 15 / 16 = 1: sweep clears a's ref bit and evicts b and c, sparing a.
        assert_eq!(ring.maybe_evict(200, 2, 180), 2);
        assert_eq!(ring.stats().0, 1);
        assert!(!a.referenced.load(Relaxed));
        assert!(a.get(0).is_some(), "second-chance slot must survive first lap");
        assert!(b.get(200).is_none());
        assert!(c.get(200).is_none());

        // Clear a's ref bit again; now a is evicted when budget requires it.
        a.referenced.store(false, Relaxed);
        assert_eq!(ring.maybe_evict(200, 0, 180), 1);
        assert_eq!(ring.stats().0, 0);
        assert!(a.get(200).is_none());
    }

    #[test]
    fn cold_frame_guard_protects_recent_psos() {
        let ring = ClockRing::<u32>::new();
        let s1 = ClockSlot::evictable(10, 100);
        let s2 = ClockSlot::evictable(20, 150);
        ring.register(&s1);
        ring.register(&s2);
        s1.referenced.store(false, Relaxed);
        s2.referenced.store(false, Relaxed);
        assert_eq!(ring.maybe_evict(200, 0, 180), 0);
        assert_eq!(ring.stats(), (2, 0, 0));
        assert_eq!(ring.maybe_evict(300, 0, 180), 1);
        assert!(s1.get(300).is_none());
        assert!(s2.get(300).is_some());
    }

    #[test]
    fn re_register_does_not_duplicate_ring_entries() {
        let ring = ClockRing::<u32>::new();
        let s = ClockSlot::evictable(7, 0);
        ring.register(&s);
        ring.register(&s);
        assert_eq!(ring.stats().0, 1);
        assert_eq!(ring.state.lock().unwrap().entries.len(), 1);
        // Simulate eviction + reload re-registration.
        s.referenced.store(false, Relaxed);
        assert_eq!(ring.maybe_evict(500, 0, 180), 1);
        assert_eq!(ring.stats().0, 0);
        let (h, inserted) = s.install(99, 500);
        assert!(inserted);
        assert_eq!(*h, 99);
        ring.register(&s);
        assert_eq!(ring.stats().0, 1);
        assert_eq!(ring.state.lock().unwrap().entries.len(), 1);
    }

    #[test]
    fn env_parsers_match_contract() {
        assert_eq!(parse_max_live(None), Some(DEFAULT_MAX_LIVE));
        assert_eq!(parse_max_live(Some("12000")), Some(12000));
        assert_eq!(parse_max_live(Some("0")), None);
        assert_eq!(parse_max_live(Some("off")), None);
        assert_eq!(parse_max_live(Some(" FALSE ")), None);
        assert_eq!(parse_cold_frames(None), DEFAULT_COLD_FRAMES);
        assert_eq!(parse_cold_frames(Some("300")), 300);
        assert_eq!(parse_cold_frames(Some("0")), DEFAULT_COLD_FRAMES);
    }
}
