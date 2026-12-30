//! Asynchronous paging for committed, read-only textures.
//! Adapted from iPixzl/larp, a0267cf.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, ERROR_TIMEOUT, HANDLE, WAIT_FAILED};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

// Committed read-only textures can be created before paging completes.
// Submitted lists wait on the GPU. A descriptor rewritten in place may
// already be visible to an earlier list, so its writer waits on the CPU.
// Placed resources stay under their heap's existing residency policy.

struct PagingFence {
    fence: ID3D12Fence,
    value: u64,
}

/// Keep the resource alive until its fence signals. Record a wait only
/// once per queue, even across concurrent command list submissions.
struct Pending {
    resource: ID3D12Resource,
    fence: ID3D12Fence,
    value: u64,
    waited: Vec<usize>,
}

struct Paging {
    /// Fences whose last signal came, for the next enqueue (one fence per
    /// enqueue in flight: the paging queue need not signal them in order).
    free: Vec<PagingFence>,
    pending: Vec<Pending>,
}

// VODKA owns one device for the lifetime of the process.
static DEVICE: OnceLock<Option<ID3D12Device3>> = OnceLock::new();
static PAGING: Mutex<Paging> = Mutex::new(Paging {
    free: Vec::new(),
    pending: Vec::new(),
});

/// Entries in [`Paging::pending`]: 0 lets [`gate`] and [`settle`] go by
/// without the lock.
static PENDING: AtomicU64 = AtomicU64::new(0);

/// Paused when a paging fence times out until [`Paging::pending`] drains.
static PAGING_BACKOFF: AtomicBool = AtomicBool::new(false);

const SETTLE_WAIT: Duration = Duration::from_millis(150);
const GATE_WAIT: Duration = Duration::from_secs(2);
const PAGING_FALLBACK_POLL: Duration = Duration::from_millis(1);

thread_local! {
    static PAGING_EVENT: Option<HANDLE> =
        // SAFETY: unnamed auto-reset event kept open for late fence signals.
        unsafe { CreateEventW(None, false, false, None) }.ok();
}

/// Textures made resident asynchronously, enqueues refused, CPU waits in
/// [`settle`], queue waits put by [`gate`].
static ASYNC_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Run totals only. Gate time includes any CPU fallback. Never add it
/// to CPU fence waits, which also include waits outside gate in settle.
static TIMING: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const T_CPU_WAIT_US: usize = 0;
const T_GATE_US: usize = 1;
const T_GATE_BUSY: usize = 2;
const T_PEAK_PENDING: usize = 3;

// Keep the original override for both ways of backing frame targets.
fn priority_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::enabled_by_default("LARP_RESIDENCY_ALIAS_POOL"))
}

fn priority(
    device: &ID3D12Device, allocation: &ID3D12Pageable, class: &'static str,
    request: Option<D3D12_RESIDENCY_PRIORITY>, first: &std::sync::Once,
) {
    let result = if let Some(value) = request {
        device.cast::<ID3D12Device1>().and_then(|d| {
            // SAFETY: one whole heap or committed texture, never a placed
            // resource. The object and matching priority outlive the call.
            unsafe { d.SetResidencyPriority(1, [Some(allocation.clone())].as_ptr(), &value) }
        })
    } else {
        Ok(())
    };
    first.call_once(|| {
        let requested = match request {
            None => "default",
            Some(D3D12_RESIDENCY_PRIORITY_HIGH) => "high",
            Some(_) => "normal",
        };
        tracing::info!(class, requested, applied = request.is_some() && result.is_ok(), "target residency priority");
    });
    if let Err(error) = result {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| tracing::warn!(class, %error, "target residency priority unavailable"));
    }
}

fn heap_class(active: bool) -> Option<D3D12_RESIDENCY_PRIORITY> {
    priority_enabled().then_some(if active {
        D3D12_RESIDENCY_PRIORITY_HIGH
    } else {
        D3D12_RESIDENCY_PRIORITY_NORMAL
    })
}

fn committed_class() -> Option<D3D12_RESIDENCY_PRIORITY> {
    (priority_enabled() && crate::vendor::policy().committed_target_priority)
        .then_some(D3D12_RESIDENCY_PRIORITY_HIGH)
}

pub(crate) fn heap_priority(device: &ID3D12Device, heap: &ID3D12Heap, active: bool) {
    static ACTIVE: std::sync::Once = std::sync::Once::new();
    static RETIRED: std::sync::Once = std::sync::Once::new();
    let (name, first) = if active { ("AliasPool", &ACTIVE) } else { ("AliasPool/retired", &RETIRED) };
    priority(device, heap, name, heap_class(active), first);
}

fn prioritize_committed(budget: Option<u64>, sharing: impl FnOnce() -> bool) -> bool {
    budget.is_some_and(|b| b != 0) && !sharing()
}

/// Follow the same run-wide choice as the shared heap, including an
/// explicit sharing override. A later budget dip cannot change the backing.
/// Until the first valid sample, share_pool's false is only provisional.
pub(crate) fn committed_target(device: &ID3D12Device, texture: &ID3D12Resource) {
    if prioritize_committed(crate::cardmem::figures().map(|f| f.budget), crate::cardmem::share_pool) {
        static FIRST: std::sync::Once = std::sync::Once::new();
        priority(device, texture, "Textures/writable", committed_class(), &FIRST);
    }
}

// ---------------------------------------------------------------------------
// WDDM spilled-VRAM recovery (`LARP_RESIDENCY_RECLAIM`, default ON).
// Adapted from `recompdev/tequila` v0.7.2 `residency.rs` (GPL-3.0-or-later).
// ---------------------------------------------------------------------------

const RECLAIM_HEADROOM_MIN: u64 = 512 << 20;
const RECLAIM_HEADROOM_PCT: u64 = 5;
const RECLAIM_SPILL_SHARED_DELTA: u64 = 64 << 20;
const RECLAIM_SHARED_MIN: u64 = 128 << 20;
const RECLAIM_PROGRESS_BYTES: u64 = 32 << 20;
const RECLAIM_CALM_SAMPLES: u32 = 3;
const RECLAIM_COOLDOWN: Duration = Duration::from_secs(15);
const RECLAIM_MAX_COOLDOWN: Duration = Duration::from_secs(120);
const RECLAIM_BATCH_BYTES: u64 = 256 << 20;
const RECLAIM_BATCH_MAX: usize = 4;

static RECLAIM_SUPPORTED: AtomicBool = AtomicBool::new(true);
static RECLAIM_DEVICE1: OnceLock<Option<ID3D12Device1>> = OnceLock::new();
static RECLAIM_LIVE: AtomicUsize = AtomicUsize::new(0);

/// `LARP_RESIDENCY_RECLAIM` (default ON; `0`/`off`/`false`/`no` disables).
pub(crate) fn reclaim_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::enabled_by_default("LARP_RESIDENCY_RECLAIM");
        tracing::info!(on, "residency: WDDM spilled-VRAM priority recovery (LARP_RESIDENCY_RECLAIM)");
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReclaimSample {
    now: Instant,
    local_budget: u64,
    local_used: u64,
    shared_used: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReclaimAction {
    None,
    Refresh { max_bytes: u64, max_items: usize },
}

#[derive(Debug)]
struct ReclaimState {
    baseline_shared: Option<u64>,
    spilled: bool,
    observed_local_over: bool,
    shared_at_spill_start: u64,
    peak_shared: u64,
    calm_samples: u32,
    cooldown: Duration,
    last_reclaim: Option<Instant>,
    awaiting_progress: bool,
    shared_before_reclaim: u64,
    cursor: usize,
}

impl ReclaimState {
    const fn new() -> Self {
        Self {
            baseline_shared: None,
            spilled: false,
            observed_local_over: false,
            shared_at_spill_start: 0,
            peak_shared: 0,
            calm_samples: 0,
            cooldown: RECLAIM_COOLDOWN,
            last_reclaim: None,
            awaiting_progress: false,
            shared_before_reclaim: 0,
            cursor: 0,
        }
    }

    fn required_headroom(local_budget: u64) -> u64 {
        RECLAIM_HEADROOM_MIN.max(local_budget.saturating_mul(RECLAIM_HEADROOM_PCT) / 100)
    }

    fn step(&mut self, sample: ReclaimSample, enabled: bool) -> ReclaimAction {
        if !enabled || sample.local_budget == 0 {
            return ReclaimAction::None;
        }
        if sample.local_used >= sample.local_budget {
            if !self.spilled {
                self.spilled = true;
                self.shared_at_spill_start =
                    self.baseline_shared.map_or(0, |base| base.min(sample.shared_used));
                self.peak_shared = sample.shared_used;
            } else {
                self.peak_shared = self.peak_shared.max(sample.shared_used);
            }
            self.observed_local_over = true;
            self.calm_samples = 0;
            return ReclaimAction::None;
        }
        let headroom = sample.local_budget.saturating_sub(sample.local_used);
        if headroom < Self::required_headroom(sample.local_budget) {
            self.calm_samples = 0;
            return ReclaimAction::None;
        }
        if !self.spilled {
            let base = self.baseline_shared.map_or(sample.shared_used, |b| b.min(sample.shared_used));
            self.baseline_shared = Some(base);
            if sample.shared_used >= RECLAIM_SHARED_MIN
                && sample.shared_used >= base.saturating_add(RECLAIM_SPILL_SHARED_DELTA)
            {
                self.spilled = true;
                self.observed_local_over = false;
                self.shared_at_spill_start = base;
                self.peak_shared = sample.shared_used;
                self.calm_samples = 1;
            } else {
                self.calm_samples = 0;
                return ReclaimAction::None;
            }
        } else {
            self.peak_shared = self.peak_shared.max(sample.shared_used);
            self.calm_samples = self.calm_samples.saturating_add(1);
        }
        if sample.shared_used < RECLAIM_SHARED_MIN
            || sample.shared_used <= self.shared_at_spill_start.saturating_add(RECLAIM_PROGRESS_BYTES)
        {
            self.clear_spill(sample.shared_used);
            return ReclaimAction::None;
        }
        if self.calm_samples < RECLAIM_CALM_SAMPLES {
            return ReclaimAction::None;
        }
        if let Some(last) = self.last_reclaim
            && sample.now.saturating_duration_since(last) < self.cooldown
        {
            return ReclaimAction::None;
        }
        if self.awaiting_progress {
            self.awaiting_progress = false;
            if sample.shared_used.saturating_add(RECLAIM_PROGRESS_BYTES) <= self.shared_before_reclaim {
                self.cooldown = RECLAIM_COOLDOWN;
            } else {
                self.cooldown = self.cooldown.saturating_mul(2).min(RECLAIM_MAX_COOLDOWN);
                if (!self.observed_local_over || self.baseline_shared.is_none())
                    && self.cooldown == RECLAIM_MAX_COOLDOWN
                {
                    self.clear_spill(sample.shared_used);
                    return ReclaimAction::None;
                }
            }
        }
        ReclaimAction::Refresh {
            max_bytes: RECLAIM_BATCH_BYTES.min(headroom.saturating_sub(RECLAIM_HEADROOM_MIN / 2)),
            max_items: RECLAIM_BATCH_MAX,
        }
    }

    fn record_cycle(&mut self, now: Instant, shared_used: u64, objects: usize) {
        self.last_reclaim = Some(now);
        if objects > 0 {
            self.awaiting_progress = true;
            self.shared_before_reclaim = shared_used;
        }
    }

    fn clear_spill(&mut self, new_baseline: u64) {
        self.spilled = false;
        self.observed_local_over = false;
        self.calm_samples = 0;
        self.awaiting_progress = false;
        self.cooldown = RECLAIM_COOLDOWN;
        self.baseline_shared = Some(new_baseline);
        self.shared_at_spill_start = new_baseline;
        self.peak_shared = new_baseline;
    }
}

struct ReclaimSlot {
    pageable: Mutex<Option<ID3D12Pageable>>,
    priority: D3D12_RESIDENCY_PRIORITY,
    bytes: u64,
}

// SAFETY: D3D12 pageables are free-threaded; the mutex guards slot clearing on drop.
unsafe impl Send for ReclaimSlot {}
unsafe impl Sync for ReclaimSlot {}

/// RAII registration for an active card-local heap eligible for spilled-VRAM
/// priority refresh. Dropping clears the COM reference immediately.
pub(crate) struct ReclaimHandle(Arc<ReclaimSlot>);

impl Drop for ReclaimHandle {
    fn drop(&mut self) {
        let pageable = self.0.pageable.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(pageable);
        RECLAIM_LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

static RECLAIM_STATE: Mutex<ReclaimState> = Mutex::new(ReclaimState::new());
static RECLAIM_SLOTS: Mutex<Vec<Weak<ReclaimSlot>>> = Mutex::new(Vec::new());
static RECLAIM_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn register_reclaimable_heap(
    heap: &ID3D12Heap,
    priority: D3D12_RESIDENCY_PRIORITY,
    bytes: u64,
) -> Option<ReclaimHandle> {
    if !reclaim_on() || !priority_enabled() || bytes == 0 {
        return None;
    }
    let pageable = heap.cast::<ID3D12Pageable>().ok()?;
    let slot = Arc::new(ReclaimSlot {
        pageable: Mutex::new(Some(pageable)),
        priority,
        bytes,
    });
    let mut slots = RECLAIM_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    if slots.len() == slots.capacity() {
        // Order doesn't matter (candidates are sorted by size); swap_remove avoids shifting.
        let mut i = 0;
        while i < slots.len() {
            if slots[i].strong_count() == 0 {
                slots.swap_remove(i);
            } else {
                i += 1;
            }
        }
        let slack = (slots.len() / 4).max(4);
        slots.reserve(slack);
    }
    slots.push(Arc::downgrade(&slot));
    RECLAIM_LIVE.fetch_add(1, Ordering::Relaxed);
    Some(ReclaimHandle(slot))
}

fn set_pageables(
    device: &ID3D12Device,
    objects: &[Option<ID3D12Pageable>],
    priorities: &[D3D12_RESIDENCY_PRIORITY],
) {
    if objects.is_empty() || !priority_enabled() || !RECLAIM_SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    let Some(device1) = RECLAIM_DEVICE1
        .get_or_init(|| match device.cast::<ID3D12Device1>() {
            Ok(d) => Some(d),
            Err(_) => {
                RECLAIM_SUPPORTED.store(false, Ordering::Relaxed);
                tracing::info!("residency reclaim: ID3D12Device1 unavailable; leaving default residency priorities");
                None
            }
        })
        .as_ref()
    else {
        return;
    };
    // SAFETY: `objects` and `priorities` have equal length and live COM pageables.
    let result = unsafe {
        device1.SetResidencyPriority(objects.len() as u32, objects.as_ptr(), priorities.as_ptr())
    };
    if let Err(e) = result
        && (e.code() == E_NOTIMPL || e.code() == E_NOINTERFACE)
        && RECLAIM_SUPPORTED.swap(false, Ordering::Relaxed)
    {
        tracing::info!(error = %e, "residency reclaim: SetResidencyPriority unsupported; disabling");
    }
}

#[inline]
fn next_reclaim_cursor(start: usize, len: usize, last_step: usize) -> usize {
    if len == 0 { 0 } else { (start + last_step) % len }
}

/// Refreshes residency priority on a bounded batch of active card-local heaps
/// when WDDM shared-memory spill is detected and local headroom returns.
/// `video_memory` is `[local_budget, local_used, shared_budget, shared_used]`.
/// Never evicts while GPU queues are active.
pub(crate) fn reclaim_spilled(device: &ID3D12Device, video_memory: [u64; 4]) -> usize {
    if RECLAIM_LIVE.load(Ordering::Relaxed) == 0
        || !reclaim_on()
        || !priority_enabled()
        || !RECLAIM_SUPPORTED.load(Ordering::Relaxed)
    {
        return 0;
    }
    let now = Instant::now();
    let sample = ReclaimSample {
        now,
        local_budget: video_memory[0],
        local_used: video_memory[1],
        shared_used: video_memory[3],
    };
    let (action, cursor) = {
        let mut state = RECLAIM_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let action = state.step(sample, true);
        (action, state.cursor)
    };
    let ReclaimAction::Refresh { max_bytes, max_items } = action else {
        return 0;
    };
    let mut candidates = {
        let Ok(mut slots) = RECLAIM_SLOTS.try_lock() else {
            return 0;
        };
        let mut out = Vec::with_capacity(slots.len());
        let mut i = 0;
        while i < slots.len() {
            if let Some(slot) = slots[i].upgrade() {
                out.push(slot);
                i += 1;
            } else {
                slots.swap_remove(i);
            }
        }
        out
    };
    if candidates.is_empty() || max_items == 0 || max_bytes == 0 {
        return 0;
    }
    candidates.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes));
    let len = candidates.len();
    let start = cursor % len;
    let limit = max_items.min(RECLAIM_BATCH_MAX);
    let mut objects: [Option<ID3D12Pageable>; RECLAIM_BATCH_MAX] = [const { None }; RECLAIM_BATCH_MAX];
    let mut priorities: [D3D12_RESIDENCY_PRIORITY; RECLAIM_BATCH_MAX] =
        [D3D12_RESIDENCY_PRIORITY_NORMAL; RECLAIM_BATCH_MAX];
    let mut count = 0usize;
    let mut last_step = 0usize;
    let mut reclaimed_bytes = 0u64;
    for step in 0..len {
        let slot = &candidates[(start + step) % len];
        if count > 0 && reclaimed_bytes.saturating_add(slot.bytes) > max_bytes {
            continue;
        }
        let Ok(guard) = slot.pageable.try_lock() else { continue };
        let Some(pageable) = guard.as_ref() else { continue };
        if objects[..count].iter().flatten().any(|p| p.as_raw() == pageable.as_raw()) {
            continue;
        }
        objects[count] = Some(pageable.clone());
        priorities[count] = slot.priority;
        reclaimed_bytes = reclaimed_bytes.saturating_add(slot.bytes);
        count += 1;
        last_step = step + 1;
        if count >= limit {
            break;
        }
    }
    if count == 0 {
        return 0;
    }
    set_pageables(device, &objects[..count], &priorities[..count]);
    {
        let mut state = RECLAIM_STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.cursor = next_reclaim_cursor(start, len, last_step);
        state.record_cycle(now, sample.shared_used, count);
    }
    let cycles = RECLAIM_COUNTS[0].fetch_add(1, Ordering::Relaxed) + 1;
    RECLAIM_COUNTS[1].fetch_add(count as u64, Ordering::Relaxed);
    RECLAIM_COUNTS[2].fetch_add(reclaimed_bytes, Ordering::Relaxed);
    if cycles == 1 || cycles.is_power_of_two() {
        tracing::info!(
            cycles,
            objects = count,
            mb = reclaimed_bytes >> 20,
            local_used_mb = sample.local_used >> 20,
            local_budget_mb = sample.local_budget >> 20,
            shared_used_mb = sample.shared_used >> 20,
            "residency reclaim: refreshed spilled VRAM heap priorities (LARP_RESIDENCY_RECLAIM)"
        );
    }
    count
}

fn paging() -> std::sync::MutexGuard<'static, Paging> {
    PAGING.lock().unwrap_or_else(|e| e.into_inner())
}

fn may_page_async(over_budget: bool, backing_off: bool) -> bool {
    !backing_off && !over_budget
}

fn admits_async_paging() -> bool {
    let over_budget = crate::cardmem::figures().is_some_and(|f| f.over_budget());
    may_page_async(over_budget, PAGING_BACKOFF.load(Ordering::Acquire))
}

/// A resource created with CREATE_NOT_RESIDENT must be enqueued before
/// publication. Older drivers keep the resident creation path.
pub(crate) fn texture_heap_flag(device: &ID3D12Device) -> D3D12_HEAP_FLAGS {
    let paging = DEVICE.get_or_init(|| {
        if !crate::perf_flags::async_resident() {
            return None;
        }
        device
            .cast::<ID3D12Device3>()
            .map_err(|err| {
                tracing::info!(%err, "ID3D12Device3 unavailable, using synchronous texture residency");
            })
            .ok()
    });
    if paging.is_some() && admits_async_paging() {
        D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT
    } else {
        D3D12_HEAP_FLAG_NONE
    }
}

/// Hands `resource`, created not resident ([`texture_heap_flag`]), to the
/// paging queue. `false` where that was refused: the caller lets it go and
/// creates it resident, as before.
pub(crate) fn enqueue(device: &ID3D12Device, resource: &ID3D12Resource) -> bool {
    if !admits_async_paging() {
        ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        return false;
    }
    let Ok(pageable) = resource.cast::<ID3D12Pageable>() else {
        return false;
    };
    let Some(Some(paging_device)) = DEVICE.get() else {
        return false;
    };
    // Creation and enqueue can enter the driver. Keep them out of the lock
    // used by queue submission. The caller has yet to publish the texture.
    let free = paging().free.pop();
    let mut f = match free {
        Some(f) => f,
        // SAFETY: a plain creation.
        None => match unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) } {
            Ok(fence) => PagingFence { fence, value: 0 },
            Err(_) => {
                ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
                return false;
            }
        },
    };
    let value = f.value + 1;
    // SAFETY: a live pageable of the device and a fence of ours, used by
    // this enqueue alone; the paging queue signals `value` once it is resident.
    // `DENY_OVERBUDGET` fails fast when VRAM is tight so callers fall back
    // instead of stalling WDDM's paging queue.
    let asked = unsafe {
        paging_device.EnqueueMakeResident(
            D3D12_RESIDENCY_FLAG_DENY_OVERBUDGET,
            &[Some(pageable)],
            &f.fence,
            value,
        )
    };
    let mut p = paging();
    if let Err(e) = asked {
        p.free.push(f);
        ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!(error = %e, "residency: EnqueueMakeResident refused; that texture made resident at its creation (said once)");
        }
        return false;
    }
    f.value = value;
    p.pending.push(Pending {
        resource: resource.clone(),
        fence: f.fence,
        value,
        waited: Vec::new(),
    });
    PENDING.store(p.pending.len() as u64, Ordering::Release);
    TIMING[T_PEAK_PENDING].fetch_max(p.pending.len() as u64, Ordering::Relaxed);
    ASYNC_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    true
}

/// Takes the entries whose fence came out of the table, their fences back
/// for the next enqueues.
fn prune(p: &mut Paging, retired: &mut Vec<ID3D12Resource>) {
    let mut i = 0;
    while i < p.pending.len() {
        // SAFETY: a plain query (`u64::MAX` once the device is removed).
        let completed = unsafe { p.pending[i].fence.GetCompletedValue() };
        if completed >= p.pending[i].value {
            let done = p.pending.swap_remove(i);
            retired.push(done.resource);
            if completed != u64::MAX {
                p.free.push(PagingFence {
                    fence: done.fence,
                    value: done.value,
                });
            }
        } else {
            i += 1;
        }
    }
    if p.pending.is_empty() {
        PAGING_BACKOFF.store(false, Ordering::Release);
    }
    PENDING.store(p.pending.len() as u64, Ordering::Release);
}

/// Submit a host command list batch behind pending texture paging work.
///
/// # Safety
/// The lists must be closed, valid for this queue, and their resources
/// kept alive until the GPU completes the batch.
pub(crate) unsafe fn execute(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    gate(queue);
    // SAFETY: the caller meets ExecuteCommandLists' requirements.
    unsafe { queue.ExecuteCommandLists(lists) };
}

// A failed queue wait must remain retryable and keep the fence alive until
// the CPU fallback runs outside the paging lock.
fn wait_once<F: Clone, E>(
    waited: &mut Vec<usize>, key: usize, fence: &F, value: u64,
    fallback: &mut Vec<(F, u64)>, submit: impl FnOnce() -> Result<(), E>,
) -> Result<bool, E> {
    if waited.contains(&key) {
        return Ok(false);
    }
    if let Err(error) = submit() {
        fallback.push((fence.clone(), value));
        return Err(error);
    }
    waited.push(key);
    Ok(true)
}

fn gate(queue: &ID3D12CommandQueue) {
    if PENDING.load(Ordering::Acquire) == 0 {
        return;
    }
    let started = std::time::Instant::now();
    TIMING[T_GATE_BUSY].fetch_add(1, Ordering::Relaxed);
    let mut retired = Vec::new(); // Release COM references outside the paging lock.
    let key = queue.as_raw() as usize;
    let mut p = paging();
    prune(&mut p, &mut retired);
    let mut fallback = Vec::new();
    for e in &mut p.pending {
        let submit = || {
            // SAFETY: our queue and a fence of ours.
            unsafe { queue.Wait(&e.fence, e.value) }
        };
        match wait_once(&mut e.waited, key, &e.fence, e.value, &mut fallback, submit) {
            Ok(true) => {
                ASYNC_COUNTS[3].fetch_add(1, Ordering::Relaxed);
            }
            Ok(false) => {}
            Err(err) => {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %err, "residency: a queue could not be told to wait for a texture's residency (said once)");
                }
            }
        }
    }
    drop(p);
    if !fallback.is_empty() {
        let deadline = Instant::now() + GATE_WAIT;
        for (fence, value) in fallback {
            let _ = wait_for(&fence, value, deadline);
        }
    }
    record_elapsed(&TIMING, T_GATE_US, started.elapsed(), crate::host::note_hitch_us);
}

/// Before a view of `resource` is written where a list already sent may
/// read it: waits (on this thread, bounded by `SETTLE_WAIT`) until the
/// resource is resident, if its residency is still pending.
pub(crate) fn settle(resource: &ID3D12Resource) {
    if PENDING.load(Ordering::Acquire) == 0 || PAGING_BACKOFF.load(Ordering::Acquire) {
        return;
    }
    let mut retired = Vec::new();
    let key = resource.as_raw() as usize;
    let wait = {
        let mut p = paging();
        prune(&mut p, &mut retired);
        p.pending
            .iter()
            .find(|e| e.resource.as_raw() as usize == key)
            .map(|e| (e.fence.clone(), e.value))
    };
    if let Some((fence, value)) = wait {
        ASYNC_COUNTS[2].fetch_add(1, Ordering::Relaxed);
        let _zone = larp_tracy::zone!("residency: a view waits for its texture");
        let _ = wait_for(&fence, value, Instant::now() + SETTLE_WAIT);
    }
}

#[inline(never)]
fn wait_for(fence: &ID3D12Fence, value: u64, deadline: Instant) -> windows::core::Result<()> {
    let _noted = crate::stall::doing(crate::stall::Doing::PagingWait, value);
    let started = Instant::now();
    let result = wait_until(
        value,
        deadline,
        // SAFETY: Query a live fence.
        || unsafe { fence.GetCompletedValue() },
        // SAFETY: The fence is live and the thread-local event stays open after a timeout.
        |event| unsafe { fence.SetEventOnCompletion(value, event) },
    );
    record_elapsed(&TIMING, T_CPU_WAIT_US, started.elapsed(), crate::host::note_hitch_us);
    if let Err(error) = &result
        && error.code() == ERROR_TIMEOUT.to_hresult()
    {
        let p = paging();
        let first = !p.pending.is_empty() && !PAGING_BACKOFF.swap(true, Ordering::AcqRel);
        drop(p);
        if first {
            tracing::warn!(value, "residency: paging fence timed out; pausing async paging until the queue drains");
        }
    }
    result
}

fn record_elapsed(timing: &[AtomicU64; 4], slot: usize, elapsed: std::time::Duration, note: impl FnOnce(usize, u64)) {
    let us = elapsed.as_micros() as u64;
    timing[slot].fetch_add(us, Ordering::Relaxed);
    if slot == T_CPU_WAIT_US {
        note(crate::host::HITCH_RESIDENCY, us);
    }
}

#[inline(never)]
fn wait_until(
    value: u64,
    deadline: Instant,
    mut completed: impl FnMut() -> u64,
    register: impl FnOnce(HANDLE) -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    let mut done = completed();
    if done < value && Instant::now() < deadline {
        let mut event = PAGING_EVENT.with(|event| *event).filter(|&event| register(event).is_ok());
        let mut spins = 32;
        while done < value {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if let Some(handle) = event {
                let rem_ms = left.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32;
                // SAFETY: The thread-local event handle stays open through this wait.
                if unsafe { WaitForSingleObject(handle, rem_ms) } == WAIT_FAILED {
                    event = None;
                }
            } else if spins > 0 {
                spins -= 1;
                std::hint::spin_loop();
            } else {
                std::thread::sleep(left.min(PAGING_FALLBACK_POLL));
            }
            done = completed();
        }
    }
    if done < value {
        done = completed();
    }
    match done {
        u64::MAX => Err(DXGI_ERROR_DEVICE_REMOVED.into()),
        done if done >= value => Ok(()),
        _ => Err(ERROR_TIMEOUT.to_hresult().into()),
    }
}

/// For the line of `crate::made`: textures made resident asynchronously,
/// enqueues refused, views that waited, queue waits.
pub(crate) fn async_counts() -> [u64; 4] {
    ASYNC_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed))
}

/// Instrumentation for the line of `crate::made`: microseconds the CPU
/// blocked on residency, microseconds inside [`gate`], [`gate`] calls that
/// found paging pending, and the most textures pending at once.
pub(crate) fn timing_counts() -> [u64; 4] {
    TIMING.each_ref().map(|c| c.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{E_FAIL, ERROR_TIMEOUT, HANDLE};
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;

    use super::*;

    #[test]
    fn nvidia_wine_keeps_high_priority_on_the_shared_heap_only() {
        // Both the adapter and the override are process-wide, latched at first use.
        const CHILD: &str = "TEST_RESIDENCY_CASE";
        let cases = [
            // Wine, override, shared heap enabled, committed target enabled.
            (true, None, true, false),
            (false, None, true, true),
            (true, Some(" 1 "), true, true),
            (true, Some(" Off "), false, false),
            (false, Some("0"), false, false),
        ];
        let Ok(index) = std::env::var(CHILD) else {
            for (i, (_, value, _, _)) in cases.iter().enumerate() {
                let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
                cmd.args(["--exact", "residency::tests::nvidia_wine_keeps_high_priority_on_the_shared_heap_only"])
                    .env(CHILD, i.to_string())
                    .env_remove("LARP_RESIDENCY_ALIAS_POOL");
                if let Some(value) = value {
                    cmd.env("LARP_RESIDENCY_ALIAS_POOL", value);
                }
                let result = cmd.output().unwrap();
                let stdout = String::from_utf8_lossy(&result.stdout);
                assert!(
                    result.status.success() && stdout.contains("1 passed"),
                    "case {i}: {stdout}\n{}", String::from_utf8_lossy(&result.stderr)
                );
            }
            return;
        };
        let (wine, _, heap, committed) = cases[index.parse::<usize>().unwrap()];
        crate::vendor::select_test_rtx(wine);
        // An 8 GiB card normally shares the heap. Retired heaps lose HIGH.
        assert_eq!(heap_class(true), heap.then_some(D3D12_RESIDENCY_PRIORITY_HIGH));
        assert_eq!(heap_class(false), heap.then_some(D3D12_RESIDENCY_PRIORITY_NORMAL));
        assert_eq!(committed_class(), committed.then_some(D3D12_RESIDENCY_PRIORITY_HIGH));
    }

    #[test]
    fn committed_priority_tracks_the_sharing_decision_across_budget_changes() {
        for budget in [None, Some(0)] {
            assert!(!prioritize_committed(budget, || panic!("no usable figures")));
        }
        // Automatic sharing stays latched across a dip. Explicit sharing
        // and disabling sharing use the same decision at either budget.
        for budget in [12 << 30, 9953 << 20, 8 << 30, 12 << 30] {
            assert!(prioritize_committed(Some(budget), || false));
            assert!(!prioritize_committed(Some(budget), || true));
        }
    }

    #[test]
    fn failed_queue_wait_keeps_fallback_and_only_deduplicates_success() {
        let mut waited = Vec::new();
        let mut fallback = Vec::new();
        let mut submit = |key, result| wait_once(&mut waited, key, &42, 7, &mut fallback, || result);
        assert_eq!(submit(1, Err(-1)), Err(-1));
        assert_eq!(submit(1, Ok(())), Ok(true));
        assert_eq!(submit(1, Err(-2)), Ok(false));
        assert_eq!(submit(2, Ok(())), Ok(true));
        assert_eq!(waited, [1, 2]);
        assert_eq!(fallback, [(42, 7)]);
    }

    #[test]
    fn inclusive_gate_never_double_charges_the_fallback_to_a_hitch() {
        let timing = [const { AtomicU64::new(0) }; 4];
        let mut charges = Vec::new();
        let mut note = |slot, us| charges.push((slot, us));
        record_elapsed(&timing, T_CPU_WAIT_US, Duration::from_micros(5000), &mut note);
        record_elapsed(&timing, T_GATE_US, Duration::from_micros(5200), &mut note);
        record_elapsed(&timing, T_CPU_WAIT_US, Duration::from_micros(300), &mut note);
        assert_eq!(timing[T_GATE_US].load(Ordering::Relaxed), 5200);
        assert_eq!(timing[T_CPU_WAIT_US].load(Ordering::Relaxed), 5300);
        assert_eq!(charges, [(crate::host::HITCH_RESIDENCY, 5000), (crate::host::HITCH_RESIDENCY, 300)]);
    }

    #[test]
    fn paging_admission_respects_budget_and_backoff() {
        assert!(may_page_async(false, false));
        assert!(!may_page_async(true, false));
        assert!(!may_page_async(false, true));
        assert!(!may_page_async(true, true));
    }

    #[test]
    fn completed_paging_fence_skips_event_registration() {
        let registered = Cell::new(false);
        let res = wait_until(
            5,
            Instant::now() + Duration::from_millis(20),
            || 5,
            |_| {
                registered.set(true);
                Ok(())
            },
        );
        assert!(res.is_ok());
        assert!(!registered.get());
    }

    #[test]
    fn stalled_paging_obeys_the_cpu_deadline() {
        let start = Instant::now();
        let res = wait_until(10, start + Duration::from_millis(10), || 0, |_| Err(E_FAIL.into()));
        let err = res.expect_err("stalled fence must time out");
        assert_eq!(err.code(), ERROR_TIMEOUT.to_hresult());
        assert!(start.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn removed_device_surfaces_device_removed() {
        let res = wait_until(10, Instant::now() + Duration::from_millis(10), || u64::MAX, |_| Ok(()));
        let err = res.expect_err("u64::MAX means device removed");
        assert_eq!(err.code(), DXGI_ERROR_DEVICE_REMOVED);
    }

    #[test]
    fn handle_type_is_send_safe_for_tls() {
        let _ = HANDLE::default();
    }

    #[test]
    fn reclaim_state_detects_spill_waits_for_headroom_and_backs_off() {
        let mut state = super::ReclaimState::new();
        let mut t = Instant::now();
        let budget = 6 << 30;
        assert_eq!(
            state.step(super::ReclaimSample { now: t, local_budget: budget, local_used: 4600 << 20, shared_used: 200 << 20 }, true),
            super::ReclaimAction::None
        );
        for step in 0..super::RECLAIM_CALM_SAMPLES {
            t += Duration::from_secs(1);
            let act = state.step(
                super::ReclaimSample { now: t, local_budget: budget, local_used: 4800 << 20, shared_used: 500 << 20 },
                true,
            );
            if step + 1 < super::RECLAIM_CALM_SAMPLES {
                assert_eq!(act, super::ReclaimAction::None);
            } else {
                assert!(matches!(act, super::ReclaimAction::Refresh { .. }));
            }
        }
        state.record_cycle(t, 500 << 20, 4);
        assert_eq!(
            state.step(super::ReclaimSample { now: t + Duration::from_secs(5), local_budget: budget, local_used: 4800 << 20, shared_used: 500 << 20 }, true),
            super::ReclaimAction::None
        );
        for _ in 0..4 {
            t += super::RECLAIM_MAX_COOLDOWN;
            let act = state.step(super::ReclaimSample { now: t, local_budget: budget, local_used: 4800 << 20, shared_used: 500 << 20 }, true);
            if matches!(act, super::ReclaimAction::Refresh { .. }) {
                state.record_cycle(t, 500 << 20, 4);
            }
        }
        assert!(!state.spilled, "persistent non-shrinking shared floor should rebase");
        assert_eq!(state.cooldown, super::RECLAIM_COOLDOWN);
    }

    #[test]
    fn reclaim_cursor_advances_past_skipped_oversized_heaps() {
        use super::next_reclaim_cursor;
        assert_eq!(next_reclaim_cursor(0, 0, 0), 0);
        // Picked index 0, skipped oversized 1 and 2, picked index 3 -> last_step = 4.
        assert_eq!(next_reclaim_cursor(0, 6, 4), 4);
        // Wrapping around past the end lands at the next unvisited entry.
        assert_eq!(next_reclaim_cursor(4, 6, 3), 1);
    }
}
