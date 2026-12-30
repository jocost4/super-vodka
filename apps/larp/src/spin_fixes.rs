//! Spin and contention fixes on three hot retail `1.0.2.1` title paths, adapted from PengVIn's
//! `spin_fixes` with cache-line-packed metadata and branchless power-of-two / `0x30` math.
//!
//! 1. **`sysCriticalSectionToken::Lock` (`+0x4B8A`)**: replaces the blind `lock cmpxchg` spin loop
//!    with Test-and-Test-and-Set (read shared first, inline `pause`, cap at [`CRITICAL_SPIN_CAP`]).
//!    Leaves the `+0x4B40` entry untouched so `lock_fn` / `audio_mix_unlock` stay intact.
//! 2. **2048-slot MPMC job queue pop (`+0x4D9_DA60`)**: inserts inline `pause` on both retry edges
//!    inside the existing 80-byte body + padding.
//! 3. **`g_frameheap` bump allocator (`+0x3_1E30`) + frame epoch (`+0x267_84B0`)**: eliminates the
//!    two 64-bit `div` loops per allocation via branchless power-of-two / symmetric `0x30` LCM
//!    and alignment math, packs the 5 table pointers into one 64-byte cache line, and serves small
//!    allocations (`<= 1024 B`) from a per-thread 8 KiB slab with zero atomics on the fast path.
//!
//! Controlled by `LARP_SPIN_FIXES` (default on; `0|off|false` disables).

use std::sync::OnceLock;

const RETAIL_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Maximum spin iterations before falling back to the title's slow wait (`+0x4BAB`).
pub const CRITICAL_SPIN_CAP: u32 = 1024;

/// Owner word of an unlocked `sysCriticalSectionToken`.
const CS_FREE: u64 = 0xFFFF_FFFF_0000_0000;

const CRITICAL_SPIN_AT: usize = 0x4B8A;
const CRITICAL_SPIN: [u8; 33] = [
    0x85, 0xED, 0x74, 0x1D, 0x49, 0xBE, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x4C,
    0x89, 0xF0, 0xF0, 0x4C, 0x0F, 0xB1, 0x3E, 0x74, 0x3D, 0xE8, 0x79, 0x6A, 0xF4, 0x04, 0xFF,
    0xCD, 0x75, 0xED,
];
const CRITICAL_SLOW: usize = 0x4BAB;
const CRITICAL_ACQUIRED: usize = 0x4BDF;
const CRITICAL_SLOW_HEAD: [u8; 13] = [
    0x49, 0xBE, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x4C, 0x39, 0xF3,
];
const CRITICAL_ACQUIRED_CODE: [u8; 7] = [0xC7, 0x46, 0x10, 0x01, 0x00, 0x00, 0x00];

const MPMC_POP_AT: usize = 0x4D9_DA60;
const MPMC_POP: [u8; 80] = [
    0x8B, 0x41, 0x04, 0x41, 0x89, 0xC0, 0x89, 0xC2, 0x41, 0x81, 0xE0, 0xFF, 0x07, 0x00, 0x00, 0x8D,
    0x42, 0x01, 0x46, 0x8B, 0x4C, 0x81, 0x08, 0x41, 0x39, 0xC1, 0x75, 0x20, 0x89, 0xD0, 0xF0, 0x44,
    0x0F, 0xB1, 0x49, 0x04, 0x39, 0xC2, 0x75, 0xDB, 0x4A, 0x8B, 0x84, 0xC1, 0x08, 0x20, 0x00, 0x00,
    0x81, 0xC2, 0x00, 0x08, 0x00, 0x00, 0x42, 0x89, 0x54, 0x81, 0x08, 0xC3, 0x79, 0xC2, 0x31, 0xC0,
    0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
];
const MPMC_POP_PAUSED: [u8; 80] = [
    0x8B, 0x41, 0x04, 0x41, 0x89, 0xC0, 0x89, 0xC2, 0x41, 0x81, 0xE0, 0xFF, 0x07, 0x00, 0x00, 0x8D,
    0x42, 0x01, 0x46, 0x8B, 0x4C, 0x81, 0x08, 0x41, 0x39, 0xC1, 0x75, 0x20, 0x89, 0xD0, 0xF0, 0x44,
    0x0F, 0xB1, 0x49, 0x04, 0x39, 0xC2, 0x75, 0x1A, 0x4A, 0x8B, 0x84, 0xC1, 0x08, 0x20, 0x00, 0x00,
    0x81, 0xC2, 0x00, 0x08, 0x00, 0x00, 0x42, 0x89, 0x54, 0x81, 0x08, 0xC3, 0x78, 0x08, 0xF3, 0x90,
    0xEB, 0xBE, 0xF3, 0x90, 0xEB, 0xBD, 0x31, 0xC0, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
];

const FRAMEHEAP_AT: usize = 0x3_1E30;
const FRAMEHEAP_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x38,
];
const FRAMEHEAP_LEAS: [(usize, [u8; 7], usize); 5] = [
    (0x3_1E45, [0x48, 0x8D, 0x15, 0x74, 0x67, 0x1D, 0x06], 0x620_85C0),
    (0x3_1EB2, [0x48, 0x8D, 0x0D, 0xE7, 0xC3, 0x77, 0x07], 0x77A_E2A0),
    (0x3_1EB9, [0x48, 0x8D, 0x35, 0x50, 0xC4, 0x77, 0x07], 0x77A_E310),
    (0x3_1ECE, [0x48, 0x8D, 0x0D, 0xFB, 0xC2, 0x77, 0x07], 0x77A_E1D0),
    (0x3_1EE0, [0x48, 0x8D, 0x05, 0x59, 0xC4, 0x77, 0x07], 0x77A_E340),
];
const FRAMEHEAP_BUFFER_STRIDE: usize = 0x18;

/// Advances the frame-heap epoch right after `frameheap_flip` (`0x267_84B0`) runs,
/// invalidating thread-local 8 KiB bump slabs for the newly flipped buffer.
/// Called from `crate::heap_events`'s existing `frameheap_flip` detour so the two
/// hooks never collide on `+0x267_84B0`.
pub fn on_frameheap_flip() {
    frameheap::advance_epoch();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Placed,
    Differs,
    Failed(&'static str),
}

fn enabled() -> bool {
    !std::env::var("LARP_SPIN_FIXES")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false"))
}

fn critical_spin_stub(base: usize) -> Vec<u8> {
    let mut code = vec![0x85, 0xED, 0x74, 0x00]; // test ebp, ebp; jz exhausted
    let to_exhausted = code.len() - 1;
    code.push(0xB8); // mov eax, CAP
    code.extend(CRITICAL_SPIN_CAP.to_le_bytes());
    code.extend([0x39, 0xC5, 0x0F, 0x47, 0xE8]); // cmp ebp, eax; cmova ebp, eax
    code.extend([0x49, 0xBE]); // movabs r14, FREE
    code.extend(CS_FREE.to_le_bytes());
    let spin = code.len();
    code.extend([0x48, 0x8B, 0x06]); // mov rax, [rsi]
    code.extend([0x4C, 0x39, 0xF0, 0x75, 0x07]); // cmp rax, r14; jne pause
    code.extend([0xF0, 0x4C, 0x0F, 0xB1, 0x3E]); // lock cmpxchg [rsi], r15
    code.extend([0x74, 0x00]); // je acquired
    let to_acquired = code.len() - 1;
    code.extend([0xF3, 0x90, 0xFF, 0xCD, 0x75]); // pause; dec ebp; jnz spin
    code.push((spin as isize - (code.len() + 1) as isize) as i8 as u8);
    let exhausted = code.len();
    code.extend(larp_loader::absolute_jump(base + CRITICAL_SLOW));
    let acquired = code.len();
    code.extend(larp_loader::absolute_jump(base + CRITICAL_ACQUIRED));
    code[to_exhausted] = (exhausted - (to_exhausted + 1)) as u8;
    code[to_acquired] = (acquired - (to_acquired + 1)) as u8;
    code
}

fn lea_target(at: usize, lea: &[u8; 7]) -> usize {
    let displacement = i32::from_le_bytes([lea[3], lea[4], lea[5], lea[6]]);
    (at + lea.len()).wrapping_add_signed(displacement as isize)
}

/// # Safety
/// `base..base + size` is mapped.
unsafe fn holds(base: usize, size: usize, rva: usize, expected: &[u8]) -> bool {
    rva.checked_add(expected.len()).is_some_and(|end| end <= size)
        // SAFETY: bounds checked above.
        && unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) } == expected
}

/// Installs the spin/contention and `g_frameheap` optimizations on retail build `1.0.2.1`.
///
/// # Safety
/// The retail image must be mapped at `base` for `size` bytes, stay mapped for the process
/// lifetime, and no title thread may be executing yet.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BLAKE3) {
        return;
    }
    if !enabled() {
        tracing::info!("spin fixes: disabled via LARP_SPIN_FIXES");
        return;
    }
    // SAFETY: caller guarantees mapped, idle retail image.
    let done = unsafe {
        [
            ("critical section spin", critical_lock(base, size)),
            ("MPMC job pop", mpmc_pop(base, size)),
            ("frame heap bump", frameheap::install(base, size)),
        ]
    };
    for (what, outcome) in done {
        match outcome {
            Outcome::Placed => tracing::info!("spin fixes: {what} placed (LARP_SPIN_FIXES)"),
            other => tracing::warn!(?other, "spin fixes: {what} left as it is"),
        }
    }
}

/// # Safety
/// As [`install`].
unsafe fn critical_lock(base: usize, size: usize) -> Outcome {
    // SAFETY: caller's contract.
    let ours = unsafe {
        holds(base, size, CRITICAL_SPIN_AT, &CRITICAL_SPIN)
            && holds(base, size, CRITICAL_SLOW, &CRITICAL_SLOW_HEAD)
            && holds(base, size, CRITICAL_ACQUIRED, &CRITICAL_ACQUIRED_CODE)
    };
    if !ours {
        return Outcome::Differs;
    }
    // SAFETY: exact retail span verified; stub preserves all live registers and jumps to verified targets.
    match unsafe {
        larp_loader::jump_stub(base + CRITICAL_SPIN_AT, &CRITICAL_SPIN, &critical_spin_stub(base))
    } {
        Ok(()) => Outcome::Placed,
        Err(e) => {
            tracing::warn!(error = %e, "spin fixes: critical section stub");
            Outcome::Failed("the stub could not be placed")
        }
    }
}

/// # Safety
/// As [`install`].
unsafe fn mpmc_pop(base: usize, size: usize) -> Outcome {
    // SAFETY: caller's contract.
    if !unsafe { holds(base, size, MPMC_POP_AT, &MPMC_POP) } {
        return Outcome::Differs;
    }
    // SAFETY: whole leaf and trailing `int3` padding verified above.
    match unsafe { larp_loader::patch(base + MPMC_POP_AT, &MPMC_POP, &MPMC_POP_PAUSED) } {
        Ok(()) => Outcome::Placed,
        Err(_) => Outcome::Failed("the system would not make it writable"),
    }
}

mod frameheap {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

    /// All 5 immutable table addresses packed into one 64-byte cache line.
    #[repr(C, align(64))]
    struct FrameHeapTables {
        aligns: usize,
        bias: usize,
        bases: usize,
        buffers: usize,
        states: usize,
    }

    static TABLES: OnceLock<FrameHeapTables> = OnceLock::new();
    static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
    static EPOCH: AtomicU32 = AtomicU32::new(0);

    type Alloc = extern "system" fn(u64, u64, u64, u64, u64) -> u64;

    const PIECE: u32 = 8192;
    const SMALL: u32 = 1024;
    const HEAPS: usize = 6;

    #[derive(Clone, Copy)]
    pub(super) struct Piece {
        pub(super) epoch: u32,
        pub(super) start: u32,
        pub(super) end: u32,
    }

    thread_local! {
        static PIECES: [[Cell<Piece>; 2]; HEAPS] = const {
            [const { [const { Cell::new(Piece { epoch: 0, start: 0, end: 0 }) }; 2] }; HEAPS]
        };
    }

    impl Piece {
        #[inline(always)]
        pub(super) fn take(
            &mut self,
            size: u32,
            reverse: bool,
            delta: u64,
            align: u64,
        ) -> Option<u32> {
            if reverse {
                let top = self.end.checked_sub(size)? & 0xFFFF_FF80;
                let placed = u32::try_from(align_down(u64::from(top), delta, align)).ok()?;
                if placed > top || placed < self.start {
                    return None;
                }
                self.end = placed;
                Some(placed)
            } else {
                let placed = u32::try_from(align_up(u64::from(self.start), delta, align)).ok()?;
                let end = placed.checked_add(size)?;
                if placed < self.start || end > self.end {
                    return None;
                }
                self.start = end;
                Some(placed)
            }
        }
    }

    #[inline(always)]
    fn small(
        state: &AtomicU64,
        heap: usize,
        size: u32,
        reverse: bool,
        delta: u64,
        align: u64,
    ) -> Option<u32> {
        if size == 0 || size > SMALL || align > u64::from(SMALL) || heap >= HEAPS {
            return None;
        }
        let epoch = EPOCH.load(Ordering::Acquire);
        if epoch == 0 {
            return None;
        }
        PIECES
            .try_with(|pieces| {
                let slot = &pieces[heap][usize::from(reverse)];
                let mut piece = slot.get();
                if piece.epoch == epoch
                    && let Some(placed) = piece.take(size, reverse, delta, align)
                {
                    slot.set(piece);
                    return Some(placed);
                }
                let start = bump(state, PIECE, reverse, delta, 128)?;
                piece = Piece {
                    epoch,
                    start,
                    end: start + PIECE,
                };
                let placed = piece.take(size, reverse, delta, align);
                slot.set(piece);
                placed
            })
            .ok()
            .flatten()
    }

    #[inline]
    pub(super) fn advance_epoch() {
        EPOCH.store(EPOCH.load(Ordering::Relaxed).wrapping_add(1).max(1), Ordering::Release);
    }

    pub(super) fn gcd(mut u: u64, mut v: u64) -> u64 {
        if u == 0 || v == 0 {
            return u | v;
        }
        let shift = (u | v).trailing_zeros();
        u >>= u.trailing_zeros();
        loop {
            v >>= v.trailing_zeros();
            if u > v {
                std::mem::swap(&mut u, &mut v);
            }
            v -= u;
            if v == 0 {
                return u << shift;
            }
        }
    }

    /// Division-free LCM for power-of-two and symmetric `0x30` alignments, matching the title's
    /// wrapping `imul` + `div` contract (`None` when either alignment is 0 or overflows to 0).
    #[inline(always)]
    pub(super) fn lcm(table: u64, caller: u64) -> Option<u64> {
        if table == 0 || caller == 0 {
            return None;
        }
        if table.is_power_of_two()
            && caller.is_power_of_two()
            && table.trailing_zeros() + caller.trailing_zeros() < 64
        {
            return Some(table.max(caller));
        }
        if table == 0x30 && caller.is_power_of_two() && caller <= (1 << 57) {
            return Some(if caller <= 16 { 0x30 } else { caller + (caller << 1) });
        }
        if caller == 0x30 && table.is_power_of_two() && table <= (1 << 57) {
            return Some(if table <= 16 { 0x30 } else { table + (table << 1) });
        }
        let result = table.wrapping_mul(caller) / gcd(table, caller);
        (result != 0).then_some(result)
    }

    /// First offset `>= off` whose address `delta + off` is aligned to `align`.
    /// Uses a branchless 3-instruction bitmask path for powers of two; exact title math otherwise.
    #[inline(always)]
    pub(super) fn align_up(off: u64, delta: u64, align: u64) -> u64 {
        if align.is_power_of_two() {
            let sum = delta.wrapping_add(off);
            off.wrapping_add(sum.wrapping_neg() & (align - 1))
        } else {
            let sum = delta.wrapping_add(off);
            let r = sum % align;
            if r == 0 {
                off
            } else {
                align.wrapping_add(off).wrapping_sub(1).wrapping_sub(align.wrapping_add(sum).wrapping_sub(1) % align)
            }
        }
    }

    /// Last offset `<= off` whose address `delta + off` is aligned to `align`.
    #[inline(always)]
    pub(super) fn align_down(off: u64, delta: u64, align: u64) -> u64 {
        if align.is_power_of_two() {
            off.wrapping_sub(delta.wrapping_add(off) & (align - 1))
        } else {
            off.wrapping_sub(delta.wrapping_add(off) % align)
        }
    }

    /// Lock-free bump of a heap's packed state word (low u32: forward top, high u32: reverse bottom).
    pub(super) fn bump(
        state: &AtomicU64,
        size: u32,
        reverse: bool,
        delta: u64,
        align: u64,
    ) -> Option<u32> {
        const MAX_OFFSET: u32 = i32::MAX as u32;
        if size > MAX_OFFSET || align == 0 || align > u64::from(MAX_OFFSET) {
            return None;
        }
        let mut seen = state.load(Ordering::Relaxed);
        loop {
            let fwd = seen as u32;
            let rev = (seen >> 32) as u32;
            if fwd > MAX_OFFSET || rev > MAX_OFFSET || fwd > rev {
                return None;
            }
            let (placed, next) = if reverse {
                let top = rev.checked_sub(size)? & 0xFFFF_FF80;
                let aligned = align_down(u64::from(top), delta, align);
                if aligned > u64::from(top) {
                    return None;
                }
                let placed = u32::try_from(aligned).ok()?;
                if placed < fwd || placed > rev {
                    return None;
                }
                (placed, u64::from(fwd) | (u64::from(placed) << 32))
            } else {
                let aligned = align_up(u64::from(fwd), delta, align);
                if aligned < u64::from(fwd) {
                    return None;
                }
                let placed = u32::try_from(aligned).ok()?;
                let end = placed.checked_add(size)?;
                if end > MAX_OFFSET || end > rev {
                    return None;
                }
                (placed, u64::from(end) | (u64::from(rev) << 32))
            };
            match state.compare_exchange_weak(seen, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Some(placed),
                Err(now) => {
                    std::hint::spin_loop();
                    seen = now;
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn original(size: u64, reverse: u64, class: u64, align: u64, heap: u64) -> u64 {
        // SAFETY: `detour` published the relocated entry before this hook could run.
        let original = unsafe { std::mem::transmute::<usize, Alloc>(ORIGINAL.load(Ordering::Acquire)) };
        original(size, reverse, class, align, heap)
    }

    extern "system" fn alloc(size: u64, reverse: u64, class: u64, align: u64, heap: u64) -> u64 {
        let Some(t) = TABLES.get() else {
            return original(size, reverse, class, align, heap);
        };
        // SAFETY: the title's alignment table, indexed by the class it passes.
        let table_align = unsafe { *((t.aligns + (class as u32 as usize) * 8) as *const u64) };
        let Some(lcm) = lcm(table_align, align) else {
            return original(size, reverse, class, align, heap);
        };
        let heap_at = heap as u32 as usize;
        // SAFETY: the title's per-heap arrays, indexed by the heap it passes.
        let (delta, heap_base, state) = unsafe {
            let bias = u64::from(*((t.bias + heap_at * 4) as *const u32));
            let heap_base = *((t.bases + heap_at * 8) as *const u64);
            let buffer = *((t.buffers + heap_at * FRAMEHEAP_BUFFER_STRIDE) as *const u64);
            let state = AtomicU64::from_ptr((t.states + heap_at * 8) as *mut u64);
            (bias.wrapping_add(heap_base).wrapping_sub(buffer), heap_base, state)
        };
        let Some(size32) = u32::try_from(size).ok().filter(|&s| s <= i32::MAX as u32) else {
            return original(size, reverse, class, align, heap);
        };
        let reverse_end = reverse as u8 != 0;
        if let Some(offset) = small(state, heap_at, size32, reverse_end, delta, lcm) {
            return u64::from(offset).wrapping_add(heap_base);
        }
        match bump(state, size32, reverse_end, delta, lcm) {
            Some(offset) => u64::from(offset).wrapping_add(heap_base),
            None => original(size, reverse, class, align, heap),
        }
    }

    /// # Safety
    /// As [`super::install`].
    pub(super) unsafe fn install(base: usize, size: usize) -> Outcome {
        // SAFETY: caller's contract.
        let ours = unsafe {
            holds(base, size, FRAMEHEAP_AT, &FRAMEHEAP_ENTRY)
                && FRAMEHEAP_LEAS.iter().all(|(at, lea, _)| holds(base, size, *at, lea))
        };
        if !ours || FRAMEHEAP_LEAS.iter().any(|&(at, lea, to)| lea_target(at, &lea) != to) {
            return Outcome::Differs;
        }
        let _ = TABLES.set(FrameHeapTables {
            aligns: base + FRAMEHEAP_LEAS[0].2,
            bias: base + FRAMEHEAP_LEAS[1].2,
            bases: base + FRAMEHEAP_LEAS[2].2,
            buffers: base + FRAMEHEAP_LEAS[3].2,
            states: base + FRAMEHEAP_LEAS[4].2,
        });
        // SAFETY: exact retail prologue verified above; zero RIP-relative operands.
        match unsafe {
            larp_loader::detour(
                base + FRAMEHEAP_AT,
                &FRAMEHEAP_ENTRY,
                &[],
                alloc as *const () as usize,
                &ORIGINAL,
            )
        } {
            Ok(()) => Outcome::Placed,
            Err(e) => {
                tracing::warn!(error = %e, "spin fixes: frame heap detour");
                Outcome::Failed("the detour could not be placed")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::frameheap::{Piece, align_down, align_up, bump, gcd, lcm};
    use std::sync::atomic::AtomicU64;

    fn ref_align_up(off: u64, delta: u64, align: u64) -> u64 {
        let sum = delta.wrapping_add(off);
        let r = sum % align;
        if r == 0 {
            off
        } else {
            align
                .wrapping_add(off)
                .wrapping_sub(1)
                .wrapping_sub(align.wrapping_add(sum).wrapping_sub(1) % align)
        }
    }

    fn ref_align_down(off: u64, delta: u64, align: u64) -> u64 {
        off.wrapping_sub(delta.wrapping_add(off) % align)
    }

    #[test]
    fn branchless_align_matches_reference_across_powers_of_two_and_wraparound() {
        let aligns = [1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 4096, 0x30];
        let deltas = [0, 1, 7, 15, 0x2F, 0x1000, u64::MAX - 7, u64::MAX];
        let offs = [0, 1, 3, 15, 16, 47, 48, 127, 128, 1023, 8192];
        for &a in &aligns {
            for &d in &deltas {
                for &o in &offs {
                    assert_eq!(align_up(o, d, a), ref_align_up(o, d, a), "up a={a} d={d} o={o}");
                    assert_eq!(align_down(o, d, a), ref_align_down(o, d, a), "down a={a} d={d} o={o}");
                }
            }
        }
    }

    #[test]
    fn lcm_matches_wrapping_formula_for_all_alignment_classes() {
        assert_eq!(lcm(0, 16), None);
        assert_eq!(lcm(16, 0), None);
        let values: [u64; 14] = [1, 2, 4, 8, 16, 32, 64, 128, 256, 4096, 0x30, 0x60, 0xC0, 24];
        for &a in &values {
            for &b in &values {
                let expected = a.wrapping_mul(b) / gcd(a, b);
                assert_eq!(lcm(a, b), (expected != 0).then_some(expected), "a={a} b={b}");
            }
        }
        assert_eq!(lcm(0x30, 1 << 57), Some((1u64 << 57) * 3));
        assert_eq!(lcm(1 << 57, 0x30), Some((1u64 << 57) * 3));
    }

    #[test]
    fn bump_and_piece_maintain_alignment_non_overlap_and_bounds() {
        let cap = 64 * 1024u32;
        let state = AtomicU64::new(u64::from(cap) << 32);
        let a = bump(&state, 100, false, 0, 16).unwrap();
        let b = bump(&state, 200, false, 0, 64).unwrap();
        assert_eq!(a % 16, 0);
        assert_eq!(b % 64, 0);
        assert!(b >= a + 100);
        let r1 = bump(&state, 128, true, 0, 128).unwrap();
        let r2 = bump(&state, 200, true, 0, 0x30).unwrap();
        assert_eq!(r1 % 128, 0);
        assert_eq!(r2 % 0x30, 0);
        assert!(r2 + 200 <= r1);
        assert_eq!(bump(&state, cap, false, 0, 16), None);

        let mut p = Piece { epoch: 1, start: 0, end: 8192 };
        let f = p.take(300, false, 0, 64).unwrap();
        let r = p.take(256, true, 0, 128).unwrap();
        assert_eq!(f % 64, 0);
        assert_eq!(r % 128, 0);
        assert!(f + 300 <= r);
        assert_eq!(p.take(8192, false, 0, 16), None);
    }
}
