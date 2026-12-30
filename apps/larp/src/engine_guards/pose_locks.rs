//! Lock-free fast-path bypass for skipped pose-evaluation nodes (`+0x50E_4750`),
//! retail build `1.0.2.1`, adapted from PengVIn's `pose_locks`.
//!
//! Uses `compare_exchange_weak` + `std::hint::spin_loop()` on contention and validates
//! only pre-TLS prologues for `WAIT` (`0x6180`) and `WAKE` (`0x62d0`) so `larp_loader`'s
//! static TLS redirection at `0x619a` / `0x62df` never causes false mismatches.
//!
//! Controlled by `LARP_POSE_LOCKS` (default on; `0|off|false` disables).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, Ordering};

use larp_loader::{call_site, patch_group, restore_bytes};

const STEP: usize = 0x50E_4750;
const FIRST: usize = 0x21_7E10;
const SECOND: usize = 0x50E_4B70;
const SKIPS: usize = 0x50E_49A0;
const WAIT: usize = 0x6180;
const WAKE: usize = 0x62D0;

const LOCK: usize = 8;
const STATE: usize = 0x60;
const FREE: i64 = 1 << 32;
const KEEP_GOING: [u8; 6] = [0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00];

const STEP_HEAD: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83];
const FIRST_HEAD: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83];
const SECOND_HEAD: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40, 0x48];
const SKIPS_HEAD: [u8; 12] = [0x48, 0x85, 0xC9, 0x74, 0x44, 0x48, 0x8B, 0x42, 0x38, 0x0F, 0xB6, 0x0D];
const WAIT_HEAD: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83];
const WAKE_HEAD: [u8; 12] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x89, 0xD6, 0x8B, 0x15, 0x4D];

const PROLOGUES: [(usize, &[u8]); 6] = [
    (STEP, &STEP_HEAD),
    (FIRST, &FIRST_HEAD),
    (SECOND, &SECOND_HEAD),
    (SKIPS, &SKIPS_HEAD),
    (WAIT, &WAIT_HEAD),
    (WAKE, &WAKE_HEAD),
];

const CALL_SITES: [(usize, [u8; 5]); 7] = [
    (0x50E_477F, [0xE8, 0x1C, 0x02, 0x00, 0x00]), // SKIPS
    (0x50E_4815, [0xE8, 0xF6, 0x35, 0x13, 0xFB]), // FIRST
    (0x50E_4862, [0xE8, 0xA9, 0x35, 0x13, 0xFB]), // FIRST
    (0x50E_48A3, [0xE8, 0x68, 0x35, 0x13, 0xFB]), // FIRST
    (0x50E_48EB, [0xE8, 0x80, 0x02, 0x00, 0x00]), // SECOND
    (0x50E_4906, [0xE8, 0x65, 0x02, 0x00, 0x00]), // SECOND
    (0x50E_4951, [0xE8, 0x1A, 0x02, 0x00, 0x00]), // SECOND
];

const LOOKS_AGAIN: [(usize, [u8; 6]); 2] = [
    (0x21_7E40, [0x0F, 0x85, 0x39, 0x02, 0x00, 0x00]),
    (0x50E_4B8F, [0x0F, 0x85, 0x8B, 0x01, 0x00, 0x00]),
];

type Slow = unsafe extern "system" fn(*mut i64, u32, *mut i64) -> u8;

struct Title {
    skips: unsafe extern "system" fn(usize, usize) -> u8,
    first: unsafe extern "system" fn(usize, f32, u8) -> u8,
    second: unsafe extern "system" fn(usize, u8),
    wait: Slow,
    wake: Slow,
}

static TITLE: OnceLock<Title> = OnceLock::new();

fn enabled() -> bool {
    !std::env::var("LARP_POSE_LOCKS")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false"))
}

#[inline]
fn take_lock(lock: &AtomicI64, mut wait: impl FnMut(&AtomicI64, &mut i64) -> bool) {
    let mut seen = lock.load(Ordering::Acquire);
    loop {
        if seen >= FREE {
            match lock.compare_exchange_weak(seen, seen - FREE, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(now) => {
                    std::hint::spin_loop();
                    seen = now;
                }
            }
        } else if wait(lock, &mut seen) {
            return;
        }
    }
}

#[inline]
fn give_back_lock(lock: &AtomicI64, mut wake: impl FnMut(&AtomicI64, &mut i64) -> bool) {
    let mut seen = lock.load(Ordering::Acquire);
    while seen < FREE {
        if seen >= 0 {
            match lock.compare_exchange_weak(seen, seen + FREE, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(now) => {
                    std::hint::spin_loop();
                    seen = now;
                }
            }
        } else if wake(lock, &mut seen) {
            return;
        }
    }
}

#[inline]
unsafe fn read_val<T: Copy>(addr: usize) -> T {
    // SAFETY: caller guarantees readability.
    unsafe { (addr as *const T).read_unaligned() }
}

#[inline]
unsafe fn write_val<T>(addr: usize, value: T) {
    // SAFETY: caller guarantees writability.
    unsafe { (addr as *mut T).write_unaligned(value) }
}

impl Title {
    unsafe fn skips_node(&self, node: usize) -> bool {
        // SAFETY: verified node layout.
        unsafe { (self.skips)(read_val(node + 0x20), read_val(node + 0x28)) != 0 }
    }

    unsafe fn take(&self, node: usize) {
        // SAFETY: verified lock word offset.
        let lock = unsafe { AtomicI64::from_ptr((node + LOCK) as *mut i64) };
        take_lock(lock, |l, seen| unsafe { (self.wait)(l.as_ptr(), 1, seen) != 0 });
    }

    unsafe fn give_back(&self, node: usize) {
        // SAFETY: verified lock word offset.
        let lock = unsafe { AtomicI64::from_ptr((node + LOCK) as *mut i64) };
        give_back_lock(lock, |l, seen| unsafe { (self.wake)(l.as_ptr(), 1, seen) != 0 });
    }

    unsafe fn skipped(&self, node: usize, begins: u8) -> bool {
        // SAFETY: verified node layout.
        unsafe {
            if !self.skips_node(node) {
                return false;
            }
            if begins != 0 {
                self.take(node);
            } else {
                self.give_back(node);
            }
            true
        }
    }
}

unsafe extern "system" fn first(node: usize, seconds: f32, begins: u8) -> u8 {
    let title = TITLE.get().expect("pose_locks initialized");
    // SAFETY: verified caller contract.
    unsafe {
        if title.skipped(node, begins) {
            1
        } else {
            (title.first)(node, seconds, begins)
        }
    }
}

unsafe extern "system" fn second(node: usize, begins: u8) {
    let title = TITLE.get().expect("pose_locks initialized");
    // SAFETY: verified caller contract.
    unsafe {
        if !title.skipped(node, begins) {
            (title.second)(node, begins);
        }
    }
}

unsafe extern "system" fn leave(owner: usize, clip: usize, step: usize, is_first: u8) -> u8 {
    let title = TITLE.get().expect("pose_locks initialized");
    // SAFETY: verified caller contract.
    unsafe {
        if (title.skips)(owner, clip) == 0 {
            return 0;
        }
        let state: u8 = read_val(step + STATE);
        let between = if is_first != 0 { 1 } else { 2 };
        if state & between == 0 {
            write_val(step + STATE, state | between);
            title.give_back(read_val(step + 0x50));
        }
        1
    }
}

#[unsafe(naked)]
unsafe extern "system" fn leaves() {
    core::arch::naked_asm!("mov r8, rsi", "mov r9d, r15d", "jmp {}", sym leave);
}

fn holds(base: usize, size: usize, rva: usize, expected: &[u8]) -> bool {
    rva.checked_add(expected.len()).is_some_and(|end| end <= size)
        // SAFETY: bounds checked above.
        && unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) } == expected
}

/// # Safety
/// `base..base + size` is the mapped idle retail `1.0.2.1` title image.
pub(super) unsafe fn install(base: usize, size: usize) {
    if !enabled() {
        tracing::info!("pose locks: disabled via LARP_POSE_LOCKS");
        return;
    }
    let ok = PROLOGUES.iter().all(|&(rva, bytes)| holds(base, size, rva, bytes))
        && CALL_SITES.iter().all(|&(rva, ref bytes)| holds(base, size, rva, bytes))
        && LOOKS_AGAIN.iter().all(|&(rva, ref bytes)| holds(base, size, rva, bytes));
    if !ok {
        tracing::warn!("pose locks: not placed, retail bytes differ");
        return;
    }
    // SAFETY: verified retail entry addresses matching Win64 ABI.
    let functions = unsafe {
        Title {
            skips: std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize) -> u8>(base + SKIPS),
            first: std::mem::transmute::<usize, unsafe extern "system" fn(usize, f32, u8) -> u8>(base + FIRST),
            second: std::mem::transmute::<usize, unsafe extern "system" fn(usize, u8)>(base + SECOND),
            wait: std::mem::transmute::<usize, Slow>(base + WAIT),
            wake: std::mem::transmute::<usize, Slow>(base + WAKE),
        }
    };
    if TITLE.set(functions).is_err() {
        return;
    }
    let hooks: [usize; 7] = [
        leaves as *const () as usize,
        first as *const () as usize,
        first as *const () as usize,
        first as *const () as usize,
        second as *const () as usize,
        second as *const () as usize,
        second as *const () as usize,
    ];
    let mut placed = 0usize;
    for (&(rva, ref old), &hook) in CALL_SITES.iter().zip(&hooks) {
        // SAFETY: verified 5-byte `E8` call site on idle image.
        if let Err(error) = unsafe { call_site(base + rva, old, hook) } {
            tracing::warn!(%error, rva = format_args!("{rva:#x}"), "pose locks: call hook failed, rolling back");
            for &(prev_rva, ref prev_old) in CALL_SITES[..placed].iter().rev() {
                // SAFETY: rolling back idle call sites we just patched.
                let _ = unsafe { restore_bytes(base + prev_rva, prev_old) };
            }
            return;
        }
        placed += 1;
    }
    // SAFETY: exact 6-byte `jne` sites verified above.
    let patch_res = unsafe {
        patch_group(&[
            (base + LOOKS_AGAIN[0].0, &LOOKS_AGAIN[0].1, &KEEP_GOING),
            (base + LOOKS_AGAIN[1].0, &LOOKS_AGAIN[1].1, &KEEP_GOING),
        ])
    };
    if let Err(error) = patch_res {
        tracing::warn!(%error, "pose locks: redundant-check NOP failed, rolling back call sites");
        for &(prev_rva, ref prev_old) in CALL_SITES.iter().rev() {
            // SAFETY: rolling back idle call sites.
            let _ = unsafe { restore_bytes(base + prev_rva, prev_old) };
        }
        return;
    }
    tracing::info!("pose locks: fast-path skip bypass placed (LARP_POSE_LOCKS)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pose_lock_fast_path_and_contended_fallback() {
        let lock = AtomicI64::new(FREE);
        let mut waits = 0;
        take_lock(&lock, |_, _| {
            waits += 1;
            true
        });
        assert_eq!(lock.load(Ordering::Relaxed), 0);
        assert_eq!(waits, 0);

        take_lock(&lock, |_, seen| {
            waits += 1;
            assert_eq!(*seen, 0);
            true
        });
        assert_eq!(waits, 1);

        let mut wakes = 0;
        give_back_lock(&lock, |_, _| {
            wakes += 1;
            true
        });
        assert_eq!(lock.load(Ordering::Relaxed), FREE);
        assert_eq!(wakes, 0);

        lock.store(-1, Ordering::Relaxed);
        give_back_lock(&lock, |_, seen| {
            wakes += 1;
            assert_eq!(*seen, -1);
            true
        });
        assert_eq!(wakes, 1);
    }
}
