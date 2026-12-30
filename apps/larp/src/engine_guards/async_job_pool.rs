//! Overflow fallback for the retail `1.0.2.1` lock-free async job pool (`+0x764_A8F0`).
//!
//! Uses a division-free reciprocal multiply for exact `JOB_SIZE (0x130 = 16 * 19)` slot index
//! computation on every job release, and adds `spin_loop()` hints on CAS contention.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use larp_loader::patch_group;

const POOL_GLOBAL_RVA: usize = 0x764_A8F0;

const EMPTY_CHECK_RVA: usize = 0x54_907;
const EMPTY_CHECK_BYTES: [u8; 12] = [
    0x49, 0x8B, 0x44, 0x24, 0x20, 0x3D, 0xFE, 0xFF, 0x01, 0x00, 0x74, 0x6F,
];

const ALLOC_SLOW_RVA: usize = 0x54_982;
const ALLOC_CONT_RVA: usize = 0x54_A45;
#[rustfmt::skip]
const ALLOC_SLOW_BYTES: [u8; 195] = [
    0x4C, 0x89, 0x74, 0x24, 0x28, 0x48, 0x89, 0x7C, 0x24, 0x30, 0x31, 0xFF, 0x44, 0x8D, 0x77, 0x01,
    0x41, 0xF6, 0xC6, 0x0F, 0x74, 0x07, 0xE8, 0x83, 0x6C, 0xEF, 0x04, 0xEB, 0x0A, 0xB9, 0x01, 0x00,
    0x00, 0x00, 0xE8, 0xF7, 0xA2, 0x8D, 0x00, 0x49, 0x8B, 0x44, 0x24, 0x20, 0x3D, 0xFE, 0xFF, 0x01,
    0x00, 0x74, 0x55, 0x4D, 0x8B, 0x4C, 0x24, 0x28, 0x89, 0xC2, 0x49, 0x89, 0xC0, 0x89, 0xC1, 0x4D,
    0x21, 0xE8, 0x45, 0x8B, 0x0C, 0x91, 0x41, 0x81, 0xE1, 0xFF, 0xFF, 0x01, 0x00, 0x4D, 0x09, 0xC1,
    0xF0, 0x4D, 0x0F, 0xB1, 0x4C, 0x24, 0x20, 0x75, 0xD3, 0xF0, 0x41, 0xFF, 0x44, 0x24, 0x10, 0x41,
    0x8B, 0x44, 0x24, 0x30, 0x4D, 0x8B, 0x44, 0x24, 0x28, 0x41, 0x09, 0x04, 0x90, 0x49, 0x8B, 0x1C,
    0x24, 0x41, 0x8B, 0x44, 0x24, 0x08, 0x48, 0x85, 0xDB, 0x74, 0x08, 0x49, 0x83, 0x7C, 0x24, 0x18,
    0x00, 0x75, 0x1D, 0x48, 0x85, 0xDB, 0x75, 0x2B, 0x81, 0xFF, 0x10, 0x27, 0x00, 0x00, 0x44, 0x89,
    0xF7, 0x0F, 0x82, 0x75, 0xFF, 0xFF, 0xFF, 0xCC, 0x44, 0x89, 0xF7, 0xE9, 0x6C, 0xFF, 0xFF, 0xFF,
    0x0F, 0xAF, 0xC1, 0x4C, 0x89, 0xE1, 0x48, 0x01, 0xC3, 0x48, 0x89, 0xDA, 0xE8, 0xFD, 0x75, 0xFF,
    0xFF, 0xEB, 0x06, 0x0F, 0xAF, 0xC1, 0x48, 0x01, 0xC3, 0x48, 0x8B, 0x7C, 0x24, 0x30, 0x4C, 0x8B,
    0x74, 0x24, 0x28,
];

const RELEASE_POOL_RVA: usize = 0x256_FD63;
const RELEASE_CONT_RVA: usize = 0x256_FDF5;
#[rustfmt::skip]
const RELEASE_POOL_BYTES: [u8; 146] = [
    0x48, 0x8B, 0x0D, 0x86, 0xAB, 0x0D, 0x05, 0x48, 0x89, 0xF0, 0x31, 0xD2, 0x41, 0xB9, 0x00, 0x00,
    0xFE, 0xFF, 0x48, 0x2B, 0x01, 0x44, 0x8B, 0x41, 0x08, 0x49, 0xF7, 0xF0, 0x48, 0x89, 0xC2, 0x48,
    0x8B, 0x41, 0x28, 0x41, 0x89, 0xD0, 0x46, 0x23, 0x0C, 0x80, 0x41, 0x09, 0xD1, 0x81, 0xE2, 0xFF,
    0xFF, 0x01, 0x00, 0x81, 0xCA, 0x00, 0x00, 0x02, 0x00, 0x41, 0x8D, 0x81, 0x00, 0x00, 0x02, 0x00,
    0x41, 0x81, 0xF9, 0x00, 0x00, 0xFE, 0xFF, 0x0F, 0x42, 0xD0, 0x48, 0x8B, 0x41, 0x20, 0xF0, 0xFF,
    0x49, 0x10, 0x41, 0x89, 0xD0, 0x81, 0xE2, 0xFF, 0xFF, 0x01, 0x00, 0x41, 0x81, 0xE0, 0x00, 0x00,
    0xFE, 0xFF, 0x4C, 0x8B, 0x59, 0x28, 0x49, 0x89, 0xC1, 0x41, 0x89, 0xC2, 0x41, 0x81, 0xE2, 0xFF,
    0xFF, 0x01, 0x00, 0x4D, 0x21, 0xF1, 0x4D, 0x01, 0xF9, 0x45, 0x09, 0xC2, 0x49, 0x09, 0xD1, 0x45,
    0x89, 0x14, 0x93, 0xF0, 0x4C, 0x0F, 0xB1, 0x49, 0x20, 0x75, 0xD7, 0x48, 0x83, 0x79, 0x18, 0x00,
    0x75, 0x2A,
];

const TRACK_ALLOC_RVA: usize = 0x4_C030;
const TRACK_FREE_RVA: usize = 0x18_9080;

const JOB_SIZE: usize = 0x130;
const EMPTY_SLOT: u32 = 0x1_FFFE;
const SLOT_MASK: u32 = 0x1_FFFF;
const GEN_MASK: u32 = 0xFFFE_0000;
const GEN_STEP: u32 = 0x0002_0000;
const TAG_MASK: u64 = 0xFFFF_FFFF_0000_0000;
const TAG_STEP: u64 = 1u64 << 32;
const FLAG_RETURN_HANDLE: u32 = 0x10;

const BRIEF_SPINS: u32 = 16;
const SLAB_SLOTS: usize = 256;
const MAX_OVERFLOW_SLOTS: usize = 65_536;

type TrackFn = unsafe extern "system" fn(*mut AsyncJobPool, *mut u8);

#[repr(C)]
struct AsyncJobPool {
    base: usize,
    stride: u32,
    count: u32,
    used: AtomicU32,
    _pad14: u32,
    tracker: usize,
    head: AtomicU64,
    links: *mut AtomicU32,
    live_mask: u32,
    _pad34: u32,
}

const _: () = {
    assert!(size_of::<AsyncJobPool>() == 0x38);
    assert!(std::mem::offset_of!(AsyncJobPool, stride) == 0x08);
    assert!(std::mem::offset_of!(AsyncJobPool, count) == 0x0C);
    assert!(std::mem::offset_of!(AsyncJobPool, used) == 0x10);
    assert!(std::mem::offset_of!(AsyncJobPool, tracker) == 0x18);
    assert!(std::mem::offset_of!(AsyncJobPool, head) == 0x20);
    assert!(std::mem::offset_of!(AsyncJobPool, links) == 0x28);
    assert!(std::mem::offset_of!(AsyncJobPool, live_mask) == 0x30);
    assert!(ALLOC_CONT_RVA - ALLOC_SLOW_RVA == ALLOC_SLOW_BYTES.len());
    assert!(RELEASE_CONT_RVA - RELEASE_POOL_RVA == RELEASE_POOL_BYTES.len());
};

#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct OverflowSlot {
    bytes: [u8; JOB_SIZE],
}

struct OverflowPool {
    free: Vec<usize>,
    allocated: usize,
    in_use: usize,
    peak: usize,
    total_allocs: u64,
}

impl OverflowPool {
    const fn new() -> Self {
        Self { free: Vec::new(), allocated: 0, in_use: 0, peak: 0, total_allocs: 0 }
    }

    fn alloc(&mut self) -> Option<(*mut u8, usize, usize, u64, bool)> {
        let mut grew = false;
        if self.free.is_empty() {
            if self.allocated >= MAX_OVERFLOW_SLOTS {
                return None;
            }
            let slab = Box::leak(
                vec![const { OverflowSlot { bytes: [0; JOB_SIZE] } }; SLAB_SLOTS].into_boxed_slice(),
            );
            self.free.reserve(SLAB_SLOTS);
            for slot in slab.iter_mut().rev() {
                self.free.push(slot.bytes.as_mut_ptr() as usize);
            }
            self.allocated += SLAB_SLOTS;
            grew = true;
        }
        let ptr = self.free.pop()?;
        self.in_use += 1;
        self.peak = self.peak.max(self.in_use);
        self.total_allocs += 1;
        OVERFLOW_LIVE.fetch_add(1, Ordering::Relaxed);
        Some((ptr as *mut u8, self.in_use, self.peak, self.total_allocs, grew))
    }

    fn free(&mut self, job: *mut u8) {
        self.free.push(job as usize);
        self.in_use = self.in_use.saturating_sub(1);
        OVERFLOW_LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static OVERFLOW_LIVE: AtomicUsize = AtomicUsize::new(0);
static OVERFLOW: Mutex<OverflowPool> = Mutex::new(OverflowPool::new());

/// Division-free exact slot index for `JOB_SIZE (0x130 = 16 * 19)`.
#[inline(always)]
pub(super) fn slot_index_for_offset(off: usize, stride: usize) -> Option<u32> {
    if stride == JOB_SIZE {
        if off & 0xF != 0 {
            return None;
        }
        let q = (off >> 4) as u64;
        if q < (1u64 << 25) {
            // ceil(2^36 / 19) = 0xD794_35E6 — exact for all q < 2^25 (pools up to 512 MiB).
            let slot = (q.wrapping_mul(0xD794_35E6) >> 36) as u32;
            (u64::from(slot).wrapping_mul(19) == q).then_some(slot)
        } else {
            (q % 19 == 0).then(|| q / 19).and_then(|v| u32::try_from(v).ok())
        }
    } else if stride != 0 && off % stride == 0 {
        u32::try_from(off / stride).ok()
    } else {
        None
    }
}

unsafe fn try_pop_pool(pool: *mut AsyncJobPool) -> *mut u8 {
    if pool.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `pool` is the title's live `AsyncJobPool`.
    unsafe {
        let base = (*pool).base;
        if base == 0 {
            return std::ptr::null_mut();
        }
        let links = (*pool).links;
        let mut head = (*pool).head.load(Ordering::Acquire);
        loop {
            let slot = head as u32;
            if slot == EMPTY_SLOT {
                return std::ptr::null_mut();
            }
            let next = (*links.add(slot as usize)).load(Ordering::Relaxed) & SLOT_MASK;
            let new_head = (head & TAG_MASK) | u64::from(next);
            match (*pool)
                .head
                .compare_exchange_weak(head, new_head, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    (*pool).used.fetch_add(1, Ordering::AcqRel);
                    let live = (*pool).live_mask;
                    (*links.add(slot as usize)).fetch_or(live, Ordering::Relaxed);
                    let job = (base + ((*pool).stride as usize).wrapping_mul(slot as usize)) as *mut u8;
                    if (*pool).tracker != 0 {
                        let track: TrackFn = std::mem::transmute(BASE.load(Ordering::Relaxed) + TRACK_ALLOC_RVA);
                        track(pool, job);
                    }
                    return job;
                }
                Err(now) => {
                    std::hint::spin_loop();
                    head = now;
                }
            }
        }
    }
}

extern "system" fn alloc_slow(pool: *mut AsyncJobPool, flags: u32) -> *mut u8 {
    for _ in 0..BRIEF_SPINS {
        std::hint::spin_loop();
        // SAFETY: `pool` comes directly from `r12` in `+0x54_8C0`.
        let job = unsafe { try_pop_pool(pool) };
        if !job.is_null() {
            return job;
        }
    }

    if flags & FLAG_RETURN_HANDLE == 0 {
        let allocated = OVERFLOW.lock().unwrap_or_else(|e| e.into_inner()).alloc();
        if let Some((job, in_use, peak, total, grew)) = allocated {
            if total == 1 || grew || total.is_power_of_two() {
                // SAFETY: `pool` is valid when non-null.
                let (pool_used, pool_count) = if pool.is_null() {
                    (0, 0)
                } else {
                    unsafe { ((*pool).used.load(Ordering::Relaxed), (*pool).count) }
                };
                tracing::info!(
                    pool_used,
                    pool_count,
                    overflow_in_use = in_use,
                    overflow_peak = peak,
                    overflow_total = total,
                    "async job pool: full, continuing in overflow slot"
                );
            }
            return job;
        }
    }

    let mut tries = 0u32;
    loop {
        tries = tries.wrapping_add(1);
        if tries & 0xF == 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        } else {
            std::hint::spin_loop();
        }
        // SAFETY: as above.
        let job = unsafe { try_pop_pool(pool) };
        if !job.is_null() {
            return job;
        }
    }
}

extern "system" fn release_job(pool: *mut AsyncJobPool, job: *mut u8) {
    if job.is_null() {
        return;
    }
    if !pool.is_null() {
        // SAFETY: `pool` is `[base + 0x764_A8F0]`.
        unsafe {
            let base = (*pool).base;
            let stride = (*pool).stride as usize;
            let count = (*pool).count as usize;
            let off = (job as usize).wrapping_sub(base);
            if base != 0
                && stride != 0
                && off < stride.saturating_mul(count)
                && let Some(slot) = slot_index_for_offset(off, stride)
            {
                let links = (*pool).links;
                let link = &*links.add(slot as usize);
                let old_gen = link.load(Ordering::Relaxed) & GEN_MASK;
                let new_gen = if old_gen < GEN_MASK {
                    old_gen.wrapping_add(GEN_STEP)
                } else {
                    GEN_STEP
                };
                (*pool).used.fetch_sub(1, Ordering::AcqRel);
                let mut head = (*pool).head.load(Ordering::Acquire);
                loop {
                    let head_idx = (head as u32) & SLOT_MASK;
                    let new_tag = (head & TAG_MASK).wrapping_add(TAG_STEP);
                    let new_head = new_tag | u64::from(slot);
                    link.store(new_gen | head_idx, Ordering::Relaxed);
                    match (*pool)
                        .head
                        .compare_exchange_weak(head, new_head, Ordering::AcqRel, Ordering::Acquire)
                    {
                        Ok(_) => break,
                        Err(now) => {
                            std::hint::spin_loop();
                            head = now;
                        }
                    }
                }
                if (*pool).tracker != 0 {
                    let track: TrackFn = std::mem::transmute(BASE.load(Ordering::Relaxed) + TRACK_FREE_RVA);
                    track(pool, job);
                }
                return;
            }
        }
    }

    if OVERFLOW_LIVE.load(Ordering::Relaxed) != 0 {
        OVERFLOW.lock().unwrap_or_else(|e| e.into_inner()).free(job);
    }
}

fn alloc_slow_patch() -> [u8; ALLOC_SLOW_BYTES.len()] {
    let mut patch = [0x90u8; ALLOC_SLOW_BYTES.len()];
    let mut i = 0;
    patch[i..i + 3].copy_from_slice(&[0x4C, 0x89, 0xE1]); // mov rcx, r12
    i += 3;
    patch[i..i + 3].copy_from_slice(&[0x8B, 0x56, 0x08]); // mov edx, dword ptr [rsi + 0x8]
    i += 3;
    patch[i..i + 2].copy_from_slice(&[0x48, 0xB8]); // movabs rax, alloc_slow
    i += 2;
    patch[i..i + 8].copy_from_slice(&(alloc_slow as *const () as usize).to_le_bytes());
    i += 8;
    patch[i..i + 2].copy_from_slice(&[0xFF, 0xD0]); // call rax
    i += 2;
    patch[i..i + 3].copy_from_slice(&[0x48, 0x89, 0xC3]); // mov rbx, rax
    i += 3;
    let rel = (ALLOC_CONT_RVA as isize) - ((ALLOC_SLOW_RVA + i + 5) as isize);
    let rel = i32::try_from(rel).expect("alloc continuation lies within rel32");
    patch[i] = 0xE9;
    patch[i + 1..i + 5].copy_from_slice(&rel.to_le_bytes());
    patch
}

fn release_pool_patch() -> [u8; RELEASE_POOL_BYTES.len()] {
    let mut patch = [0x90u8; RELEASE_POOL_BYTES.len()];
    let mut i = 0;
    patch[i..i + 7].copy_from_slice(&RELEASE_POOL_BYTES[..7]); // mov rcx, qword ptr [rip + 0x50dab86]
    i += 7;
    patch[i..i + 3].copy_from_slice(&[0x48, 0x89, 0xF2]); // mov rdx, rsi
    i += 3;
    patch[i..i + 2].copy_from_slice(&[0x48, 0xB8]); // movabs rax, release_job
    i += 2;
    patch[i..i + 8].copy_from_slice(&(release_job as *const () as usize).to_le_bytes());
    i += 8;
    patch[i..i + 2].copy_from_slice(&[0xFF, 0xD0]); // call rax
    i += 2;
    let rel = (RELEASE_CONT_RVA as isize) - ((RELEASE_POOL_RVA + i + 2) as isize);
    let rel = i8::try_from(rel).expect("release continuation lies within rel8");
    patch[i] = 0xEB;
    patch[i + 1] = rel as u8;
    patch
}

fn holds(base: usize, size: usize, rva: usize, expected: &[u8]) -> bool {
    rva.checked_add(expected.len()).is_some_and(|end| end <= size)
        // SAFETY: bounds checked above.
        && unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) } == expected
}

/// # Safety
/// `base..base + size` is the mapped idle retail `1.0.2.1` title image.
pub(super) unsafe fn install(base: usize, size: usize) {
    if !holds(base, size, EMPTY_CHECK_RVA, &EMPTY_CHECK_BYTES)
        || !holds(base, size, ALLOC_SLOW_RVA, &ALLOC_SLOW_BYTES)
        || !holds(base, size, RELEASE_POOL_RVA, &RELEASE_POOL_BYTES)
        || POOL_GLOBAL_RVA.checked_add(8).is_none_or(|end| end > size)
    {
        tracing::warn!("async job pool: overflow fallback not placed, retail bytes differ");
        return;
    }
    BASE.store(base, Ordering::Relaxed);
    let slow = alloc_slow_patch();
    let release = release_pool_patch();
    // SAFETY: exact retail byte spans verified above; idle image.
    match unsafe {
        patch_group(&[
            (base + ALLOC_SLOW_RVA, &ALLOC_SLOW_BYTES, slow.as_slice()),
            (base + RELEASE_POOL_RVA, &RELEASE_POOL_BYTES, release.as_slice()),
        ])
    } {
        Ok(()) => tracing::info!(
            alloc = format_args!("{ALLOC_SLOW_RVA:#x}"),
            release = format_args!("{RELEASE_POOL_RVA:#x}"),
            "async job pool: overflow fallback placed (LARP_ENGINE_GUARDS)"
        ),
        Err(error) => tracing::warn!(%error, "async job pool: overflow fallback not placed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_index_for_offset_is_exact_without_division() {
        for slot in 0..65_536usize {
            let off = slot * JOB_SIZE;
            assert_eq!(slot_index_for_offset(off, JOB_SIZE), Some(slot as u32), "slot={slot}");
            assert_eq!(slot_index_for_offset(off + 1, JOB_SIZE), None);
            assert_eq!(slot_index_for_offset(off + 16, JOB_SIZE), None);
            assert_eq!(slot_index_for_offset(off + 0x120, JOB_SIZE), None);
        }
        assert_eq!(slot_index_for_offset(0x400, 0x100), Some(4));
        assert_eq!(slot_index_for_offset(0x401, 0x100), None);
        assert_eq!(slot_index_for_offset(0, 0), None);
    }

    #[test]
    fn overflow_pool_allocs_reuses_and_tracks_peak() {
        let mut pool = OverflowPool::new();
        let (a, in_use, peak, total, grew) = pool.alloc().unwrap();
        assert_eq!((in_use, peak, total, grew), (1, 1, 1, true));
        let (b, in_use, peak, total, grew) = pool.alloc().unwrap();
        assert_eq!((in_use, peak, total, grew), (2, 2, 2, false));
        assert_ne!(a, b);
        pool.free(a);
        let (c, in_use, peak, total, grew) = pool.alloc().unwrap();
        assert_eq!((c, in_use, peak, total, grew), (a, 2, 2, 3, false));
        pool.free(b);
        pool.free(c);
        assert_eq!(pool.in_use, 0);
        assert_eq!(pool.peak, 2);
    }
}
