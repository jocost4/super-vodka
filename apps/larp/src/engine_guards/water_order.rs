//! Order fix for the title's render-side water disturbers against their per-frame
//! rotation (retail build `1.0.2.1`), adapted from PengVIn's `water_order`.
//!
//! Controlled by `LARP_WATER_ORDER` (default on; `0|off|false` disables).

use std::cell::Cell;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Mutex, MutexGuard, TryLockError};

use larp_loader::{call_site, detour, jmp_site, title_tls_block, title_tls_index};

const MANAGERS: [usize; 2] = [0x0A4D_C080, 0x0A6F_C7E0];
const LOCK: usize = 0x40;
const SELECTOR: usize = 0x9D310;
const BANKS: [usize; 2] = [0x2D2F0, 0x65300];
const RECORD: usize = 0xB0;
const SET_CAP: usize = 128;
const GUEST_ID: usize = 0x1454;
const STALL_SWAPS: u64 = 2;

const _: () = {
    let mut i = 0;
    while i < MANAGERS.len() {
        assert!((MANAGERS[i] + LOCK).is_multiple_of(8));
        assert!((MANAGERS[i] + SELECTOR).is_multiple_of(4));
        assert!((MANAGERS[i] + BANKS[0] + 4).is_multiple_of(4));
        assert!((MANAGERS[i] + BANKS[1] + 4).is_multiple_of(4));
        i += 1;
    }
    assert!(GUEST_ID.is_multiple_of(4));
};

const PASS_FN: usize = 0x262_3BD0;
const SUBMIT_FN: usize = 0x8E_0B50;
const APPEND_FN: usize = 0xED_0890;
const ROTATE_FN: usize = 0x39_5990;
const SWAP_FN: usize = 0x8D_E430;
const LOCK_FN: usize = 0x4B40;
const UNLOCK_FN: usize = 0x4D9_DAB0;
const WATER_PASS_OUTER_FN: usize = 0xA8_DDE0;
const WATER_PASS_DISPLACED: [u8; 5] = [0x53, 0x48, 0x83, 0xEC, 0x20];
const COUNT_FN: usize = 0x62_B420;
const COUNT_PROLOGUE: [u8; 9] = [0x56, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE];

#[derive(Clone, Copy, Debug)]
struct Site {
    at: usize,
    bytes: [u8; 5],
    to: usize,
}

impl Site {
    const fn decoded(&self) -> usize {
        let b = self.bytes;
        let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
        (self.at as i64 + 5 + rel as i64) as usize
    }
}

const fn site(at: usize, bytes: [u8; 5], to: usize) -> Site {
    Site { at, bytes, to }
}

const PASS_SITE: Site = site(0x0A8_DE37, [0xE8, 0x94, 0x5D, 0xB9, 0x01], PASS_FN);
const SUBMIT_SITES: [Site; 3] = [
    site(0x0AA_453B, [0xE8, 0x10, 0xC6, 0xE3, 0xFF], SUBMIT_FN),
    site(0x0AA_49ED, [0xE8, 0x5E, 0xC1, 0xE3, 0xFF], SUBMIT_FN),
    site(0x0AA_4B0A, [0xE8, 0x41, 0xC0, 0xE3, 0xFF], SUBMIT_FN),
];
const SWAP_SITE: Site = site(0x08D_E424, [0xE8, 0x07, 0x00, 0x00, 0x00], SWAP_FN);
const ROUTE_TAIL: Site = site(0x0ED_06AA, [0xE9, 0xE1, 0x01, 0x00, 0x00], APPEND_FN);
const ROTATE_TAIL: Site = site(0x039_5984, [0xE9, 0x07, 0x00, 0x00, 0x00], ROTATE_FN);
const COUNT_LOCKED_SITE: Site = site(0x062_AEF0, [0xE8, 0x2B, 0x05, 0x00, 0x00], COUNT_FN);
const COUNT_UNLOCKED_SITES: [Site; 7] = [
    site(0x062_AD32, [0xE8, 0xE9, 0x06, 0x00, 0x00], COUNT_FN),
    site(0x088_CF4A, [0xE8, 0xD1, 0xE4, 0xD9, 0xFF], COUNT_FN),
    site(0x153_4DB0, [0xE8, 0x6B, 0x66, 0x0F, 0xFF], COUNT_FN),
    site(0x0AA_3AAA, [0xE8, 0x71, 0x79, 0xB8, 0xFF], COUNT_FN),
    site(0x1FE_3B4E, [0xE8, 0xCD, 0x78, 0x64, 0xFE], COUNT_FN),
    site(0x0D3_0F0E, [0xE8, 0x0D, 0xA5, 0x8F, 0xFF], COUNT_FN),
    site(0x0D3_0FCF, [0xE8, 0x4C, 0xA4, 0x8F, 0xFF], COUNT_FN),
];

fn sites() -> impl Iterator<Item = Site> {
    [PASS_SITE, SWAP_SITE, ROUTE_TAIL, ROTATE_TAIL, COUNT_LOCKED_SITE]
        .into_iter()
        .chain(SUBMIT_SITES)
        .chain(COUNT_UNLOCKED_SITES)
}

const LOCK_TLS_LOAD_AT: usize = 0x4B52;
const LOCK_TLS_LOAD_RAW: [u8; 9] = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00];
const LOCK_TLS_LOAD_NOP4: [u8; 4] = [0x0F, 0x1F, 0x40, 0x00];

fn tls_load_matches(got: &[u8], redirected: bool) -> bool {
    if redirected {
        got.len() == LOCK_TLS_LOAD_RAW.len() && got[0] == 0xE8 && got[5..9] == LOCK_TLS_LOAD_NOP4
    } else {
        got == LOCK_TLS_LOAD_RAW
    }
}

const VERIFY: [(usize, &[u8], &str); 16] = [
    (0x39_5980, &[0x48, 0x8B, 0x49, 0x38], "the rotation thunk's manager A"),
    (
        ROTATE_FN,
        &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0x48, 0x83, 0xC1, 0x40],
        "the rotation's lock of A",
    ),
    (0x39_59B2, &[0x48, 0x8D, 0xBE, 0x60, 0x07, 0x22, 0x00], "the rotation's B = A + 0x220760"),
    (0x39_59E0, &[0x8B, 0x81, 0x10, 0xD3, 0x09, 0x00], "the selector flip"),
    (0x39_5A15, &[0x48, 0x69, 0xC0, 0x10, 0x80, 0x03, 0x00], "the bank stride"),
    (
        0x39_5A1C,
        &[0x48, 0xC7, 0x84, 0x06, 0xF0, 0xD2, 0x02, 0x00, 0x00, 0x04, 0x00, 0x00],
        "the new write bank's reset",
    ),
    (
        0x39_5A30,
        &[0x89, 0xC8, 0xC1, 0xE9, 0x1F, 0x01, 0xC1, 0x83, 0xE1, 0xFE, 0x29, 0xC8, 0xC3],
        "the bank of a selector",
    ),
    (0xED_08FB, &[0x48, 0x8D, 0x71, 0x40], "the append's lock at +0x40"),
    (0xED_0921, &[0x42, 0x8B, 0x84, 0x37, 0xF4, 0xD2, 0x02, 0x00], "the append's count at +4"),
    (
        0xED_0A40,
        &[0x8B, 0x48, 0x04, 0x8D, 0x51, 0x01, 0x48, 0x69, 0xC9, 0xE0, 0x00, 0x00, 0x00, 0x89, 0x50, 0x04],
        "the append's count increment",
    ),
    (LOCK_FN, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53], "the lock routine"),
    (
        0x4B5B,
        &[0x48, 0x89, 0xCE, 0x48, 0x8B, 0x00, 0x8B, 0xB8, 0x54, 0x14, 0x00, 0x00],
        "the lock's owner id at TLS +0x1454",
    ),
    (
        0x4B70,
        &[0x48, 0x89, 0xD8, 0x48, 0xC1, 0xE8, 0x20, 0x39, 0xC7],
        "the lock owner in the high half",
    ),
    (UNLOCK_FN, &[0x48, 0x8B, 0x01, 0xFF, 0x49, 0x10, 0x75, 0x2A], "the unlock routine"),
    (COUNT_FN, &COUNT_PROLOGUE, "the count routine"),
    (WATER_PASS_OUTER_FN, &WATER_PASS_DISPLACED, "the water pass's caller"),
];

fn enabled() -> bool {
    !std::env::var("LARP_WATER_ORDER")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false"))
}

// ---------------------------------------------------------------------------
// Pure ordering logic.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Now,
    Defer,
    Native(Why),
    Stalled { flush_waiting: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    Unsynced,
    Overflow,
    Extra,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rotated {
    Idle,
    Replay,
    ReplayStale,
    FlushForeign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverflowWrite {
    generation: u64,
    flush_waiting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Waiting {
    pass: u64,
    began: u64,
}

#[derive(Debug)]
struct Ledger {
    rotations: u64,
    rotated_at: u64,
    owner: u64,
    waiting: Option<Waiting>,
    selectors: [u32; 2],
}

impl Ledger {
    const fn new() -> Self {
        Self { rotations: 0, rotated_at: 0, owner: 0, waiting: None, selectors: [0; 2] }
    }

    fn overflow_write(&mut self, pass: u64, swaps: u64) -> OverflowWrite {
        if self.rotations == 0 {
            return OverflowWrite { generation: 0, flush_waiting: false };
        }
        if swaps >= self.rotated_at.saturating_add(STALL_SWAPS) {
            self.owner = 0;
            return OverflowWrite {
                generation: self.rotations,
                flush_waiting: self.waiting.take().is_some(),
            };
        }
        if self.owner == 0 {
            self.owner = pass;
        }
        OverflowWrite { generation: self.rotations, flush_waiting: false }
    }

    fn pass_end(&mut self, pass: u64, began: u64, swaps: u64, overflow_gen: Option<u64>) -> End {
        if self.rotations == 0 {
            return End::Native(Why::Unsynced);
        }
        if swaps >= self.rotated_at.saturating_add(STALL_SWAPS) {
            self.owner = 0;
            return End::Stalled { flush_waiting: self.waiting.take().is_some() };
        }
        if let Some(written) = overflow_gen {
            if written == self.rotations && self.owner == 0 {
                self.owner = pass;
            }
            return End::Native(Why::Overflow);
        }
        let early = self.rotated_at < began;
        if !early && (self.owner == 0 || self.owner == pass) {
            self.owner = pass;
            return End::Now;
        }
        if self.waiting.is_none() {
            self.waiting = Some(Waiting { pass, began });
            return End::Defer;
        }
        End::Native(Why::Extra)
    }

    fn rotated(&mut self, swaps: u64, selectors: [u32; 2]) -> Rotated {
        let first = self.rotations == 0;
        let flipped = selectors[0] == self.selectors[0] ^ 1 && selectors[1] == self.selectors[1] ^ 1;
        self.rotations = self.rotations.saturating_add(1);
        self.rotated_at = swaps;
        self.selectors = selectors;
        self.owner = 0;
        let Some(waiting) = self.waiting.take() else {
            return Rotated::Idle;
        };
        if !first && !flipped {
            return Rotated::FlushForeign;
        }
        self.owner = waiting.pass;
        if swaps > waiting.began.saturating_add(1) { Rotated::ReplayStale } else { Rotated::Replay }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Manager {
    A = 0,
    B = 1,
}

impl Manager {
    const BOTH: [Manager; 2] = [Manager::A, Manager::B];

    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReaderCache {
    active: bool,
    staged: [Option<i32>; 2],
}

impl ReaderCache {
    const IDLE: Self = Self { active: false, staged: [None; 2] };
    const ENTERED: Self = Self { active: true, staged: [None; 2] };

    fn record(&mut self, manager: Manager, count: i32) {
        if self.active {
            self.staged[manager.index()] = Some(count);
        }
    }

    fn resolve(&self, manager: Manager, live: i32) -> i32 {
        match self.staged[manager.index()] {
            Some(staged) if self.active => staged,
            _ => live,
        }
    }
}

// ---------------------------------------------------------------------------
// Guest state & non-blocking gate.

static BASE: AtomicUsize = AtomicUsize::new(0);
static WATER_PASS_ORIG: AtomicUsize = AtomicUsize::new(0);
static PASSES: AtomicU64 = AtomicU64::new(0);
static SWAPS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Record([u8; RECORD]);

struct Entry {
    manager: Manager,
    record: Record,
}

const _: () = assert!(std::mem::align_of::<Record>() == 16);
const _: () = assert!(std::mem::offset_of!(Entry, record).is_multiple_of(16));

struct Set {
    pass: u64,
    began: u64,
    overflow: bool,
    written_gen: Option<u64>,
    entries: Vec<Entry>,
}

impl Set {
    fn new() -> Box<Self> {
        Box::new(Self {
            pass: 0,
            began: 0,
            overflow: false,
            written_gen: None,
            entries: Vec::with_capacity(SET_CAP),
        })
    }

    fn reset(&mut self, pass: u64, began: u64) {
        self.pass = pass;
        self.began = began;
        self.overflow = false;
        self.written_gen = None;
        self.entries.clear();
    }
}

thread_local! {
    static STAGE: Cell<Option<Box<Set>>> = const { Cell::new(None) };
    static OPEN: Cell<bool> = const { Cell::new(false) };
    static INPUT: Cell<usize> = const { Cell::new(0) };
    static READER_CACHE: Cell<ReaderCache> = const { Cell::new(ReaderCache::IDLE) };
}

struct State {
    ledger: Ledger,
    spare: Option<Box<Set>>,
}

const BIT_ACTIVE: u8 = 1 << 0;
const BIT_WAITING: u8 = 1 << 1;
const BIT_DROP_COUNTED: u8 = 1 << 2;

struct SharedGate {
    state: Mutex<State>,
    status: AtomicU8,
}

impl SharedGate {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State { ledger: Ledger::new(), spare: None }),
            status: AtomicU8::new(0),
        }
    }

    fn is_active(&self) -> bool {
        (self.status.load(Acquire) & BIT_ACTIVE) != 0
    }

    fn activate(&self) {
        let _ = self.status.fetch_update(AcqRel, Acquire, |cur| Some(cur | BIT_ACTIVE));
    }

    fn enter(&self, owns_locks: bool) -> Option<SharedGuard<'_>> {
        if !owns_locks {
            self.latch_off("the title's manager locks are not held as verified");
            return None;
        }
        match self.state.try_lock() {
            Ok(guard) => Some(SharedGuard { gate: self, guard, _not_send: PhantomData }),
            Err(TryLockError::WouldBlock) => {
                self.latch_off("its shared state was entered twice");
                None
            }
            Err(TryLockError::Poisoned(_)) => {
                self.latch_off("its shared state was poisoned by a panicked hook");
                None
            }
        }
    }

    fn latch_off(&self, why: &str) {
        let mut latched_now = false;
        let mut dropped_now = false;
        let _ = self.status.fetch_update(AcqRel, Acquire, |cur| {
            latched_now = (cur & BIT_ACTIVE) != 0;
            let mut next = cur & !BIT_ACTIVE;
            dropped_now = (next & BIT_WAITING) != 0 && (next & BIT_DROP_COUNTED) == 0;
            if dropped_now {
                next |= BIT_DROP_COUNTED;
            }
            Some(next)
        });
        if latched_now {
            tracing::warn!(
                "water order: {why}; off for the rest of this run, every water disturber takes the title's own path"
            );
        }
        if dropped_now {
            tracing::warn!(
                "water order: one held set of water disturbers was dropped when the switch went off"
            );
        }
    }

    fn try_return_spare(&self, spare: Box<Set>) {
        if let Ok(mut guard) = self.state.try_lock()
            && guard.spare.is_none()
        {
            guard.spare = Some(spare);
        }
    }
}

struct SharedGuard<'a> {
    gate: &'a SharedGate,
    guard: MutexGuard<'a, State>,
    _not_send: PhantomData<*const ()>,
}

impl SharedGuard<'_> {
    fn state(&mut self) -> &mut State {
        &mut self.guard
    }
}

impl Drop for SharedGuard<'_> {
    fn drop(&mut self) {
        let waiting = self.guard.ledger.waiting.is_some();
        let mut dropped_now = false;
        let _ = self.gate.status.fetch_update(AcqRel, Acquire, |cur| {
            let mut next = if waiting { cur | BIT_WAITING } else { cur & !BIT_WAITING };
            dropped_now = waiting && (next & BIT_ACTIVE) == 0 && (next & BIT_DROP_COUNTED) == 0;
            if dropped_now {
                next |= BIT_DROP_COUNTED;
            }
            Some(next)
        });
        if dropped_now {
            tracing::warn!(
                "water order: one held set of water disturbers was dropped when the switch went off"
            );
        }
    }
}

static SHARED: SharedGate = SharedGate::new();

fn enter_shared(id: u32) -> Option<SharedGuard<'static>> {
    SHARED.enter(owns(Manager::A, id) && owns(Manager::B, id))
}

fn guarded<R>(f: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        Err(_) => {
            SHARED.latch_off("a hook panicked");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Guest calls (Win64 ABI).

type Title1 = unsafe extern "system" fn(usize) -> usize;
type Title2 = unsafe extern "system" fn(usize, usize) -> usize;
type Title4 = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
type CountFn = unsafe extern "system" fn(usize) -> i32;

fn base() -> usize {
    BASE.load(Acquire)
}

fn manager(m: Manager) -> usize {
    base() + MANAGERS[m.index()]
}

fn manager_at(addr: usize) -> Option<Manager> {
    Manager::BOTH.into_iter().find(|&m| manager(m) == addr)
}

fn lock_of(m: Manager) -> usize {
    manager(m) + LOCK
}

fn call1(rva: usize, a: usize) -> usize {
    // SAFETY: `rva` was verified before `BASE` was stored.
    unsafe { std::mem::transmute::<usize, Title1>(base() + rva)(a) }
}

fn call4(rva: usize, a: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: `rva` was verified before `BASE` was stored.
    unsafe { std::mem::transmute::<usize, Title4>(base() + rva)(a, b, c, d) }
}

fn append(m: usize, record: usize) -> usize {
    // SAFETY: `APPEND_FN` reads only `rcx` and `rdx` (16-byte aligned record).
    unsafe { std::mem::transmute::<usize, Title2>(base() + APPEND_FN)(m, record) }
}

fn count_of(m: usize) -> i32 {
    // SAFETY: `COUNT_FN` reads only `rcx` and returns `i32`.
    unsafe { std::mem::transmute::<usize, CountFn>(base() + COUNT_FN)(m) }
}

fn load_u32(addr: usize) -> u32 {
    // SAFETY: 4-aligned field inside mapped title image or TLS block.
    unsafe { AtomicU32::from_ptr(addr as *mut u32) }.load(Relaxed)
}

fn load_u64(addr: usize) -> u64 {
    // SAFETY: 8-aligned field inside mapped title image.
    unsafe { AtomicU64::from_ptr(addr as *mut u64) }.load(Relaxed)
}

fn selector(m: Manager) -> u32 {
    load_u32(manager(m) + SELECTOR)
}

fn guest_id() -> u32 {
    title_tls_block().map_or(0, |block| load_u32(block + GUEST_ID))
}

fn owns(m: Manager, id: u32) -> bool {
    id != 0 && id != u32::MAX && (load_u64(lock_of(m)) >> 32) as u32 == id
}

struct TitleLocks(());

impl TitleLocks {
    fn take() -> Self {
        call1(LOCK_FN, lock_of(Manager::A));
        call1(LOCK_FN, lock_of(Manager::B));
        Self(())
    }
}

impl Drop for TitleLocks {
    fn drop(&mut self) {
        call1(UNLOCK_FN, lock_of(Manager::B));
        call1(UNLOCK_FN, lock_of(Manager::A));
    }
}

fn commit(set: &Set) {
    for entry in &set.entries {
        append(manager(entry.manager), entry.record.0.as_ptr() as usize);
    }
}

fn flush_waiting_set(mut waiting: Box<Set>) {
    commit(&waiting);
    waiting.entries.clear();
    SHARED.try_return_spare(waiting);
}

fn emptied(mut set: Box<Set>) -> Box<Set> {
    set.entries.clear();
    set.overflow = false;
    set.written_gen = None;
    set
}

// ---------------------------------------------------------------------------
// Pass lifecycle.

struct OpenPass(());

impl Drop for OpenPass {
    fn drop(&mut self) {
        OPEN.set(false);
    }
}

fn open_pass() -> Option<OpenPass> {
    if !SHARED.is_active() || OPEN.get() {
        return None;
    }
    let pass = PASSES.fetch_add(1, Relaxed) + 1;
    let began = SWAPS.load(Relaxed);
    let mut set = STAGE.try_with(Cell::take).ok()?.unwrap_or_else(Set::new);
    set.reset(pass, began);
    STAGE.try_with(|s| s.set(Some(set))).ok()?;
    OPEN.set(true);
    Some(OpenPass(()))
}

fn close_pass(open: OpenPass) {
    drop(open);
    let Ok(Some(set)) = STAGE.try_with(Cell::take) else {
        return;
    };
    let keep = if set.entries.is_empty() && !set.overflow { Some(set) } else { end(set) };
    let _ = STAGE.try_with(|s| s.set(keep));
}

fn end(set: Box<Set>) -> Option<Box<Set>> {
    let _locks = TitleLocks::take();
    let swaps = SWAPS.load(Relaxed);
    let Some(mut shared) = enter_shared(guest_id()) else {
        commit(&set);
        return Some(emptied(set));
    };
    let end = if SHARED.is_active() {
        shared.state().ledger.pass_end(set.pass, set.began, swaps, set.written_gen)
    } else {
        End::Native(Why::Off)
    };
    let (to_flush, to_commit, keep) = match end {
        End::Defer => (None, None, shared.state().spare.replace(set).map(emptied)),
        End::Stalled { flush_waiting } => {
            let waiting = flush_waiting.then(|| shared.state().spare.take()).flatten();
            (waiting, Some(set), None)
        }
        End::Now | End::Native(_) => (None, Some(set), None),
    };
    drop(shared);
    if let Some(waiting) = to_flush {
        flush_waiting_set(waiting);
    }
    if let Some(set) = to_commit {
        commit(&set);
        Some(emptied(set))
    } else {
        keep
    }
}

struct OverflowInput {
    manager: Manager,
    record: usize,
    swaps: u64,
}

fn flush_overflow<C>(
    ctx: &mut C,
    set: &mut Set,
    input: OverflowInput,
    enter_ledger: impl FnOnce(&mut C, u64, u64) -> OverflowWrite,
    flush_waiting: impl FnOnce(&mut C),
    flush_prefix: impl FnOnce(&mut C, &Set),
    flush_one: impl FnOnce(&mut C, Manager, usize),
) {
    let step = enter_ledger(ctx, set.pass, input.swaps);
    if step.flush_waiting {
        flush_waiting(ctx);
    }
    if !set.entries.is_empty() {
        flush_prefix(ctx, set);
        set.entries.clear();
    }
    flush_one(ctx, input.manager, input.record);
    set.overflow = true;
    set.written_gen = Some(step.generation);
}

fn keep(set: &mut Set, manager_id: Manager, record: usize) -> bool {
    if !set.overflow && set.entries.len() < SET_CAP {
        // SAFETY: `record` is live on this thread during `submit`.
        let bytes = unsafe { (record as *const [u8; RECORD]).read_unaligned() };
        set.entries.push(Entry { manager: manager_id, record: Record(bytes) });
        return true;
    }
    let _locks = TitleLocks::take();
    let swaps = SWAPS.load(Relaxed);
    let Some(mut shared) = enter_shared(guest_id()) else {
        if !set.entries.is_empty() {
            commit(set);
            set.entries.clear();
        }
        set.overflow = true;
        return false;
    };
    if !SHARED.is_active() {
        drop(shared);
        if !set.entries.is_empty() {
            commit(set);
            set.entries.clear();
        }
        set.overflow = true;
        return false;
    }
    let mut waiting: Option<Box<Set>> = None;
    flush_overflow(
        &mut waiting,
        set,
        OverflowInput { manager: manager_id, record, swaps },
        |w, pass, sw| {
            let step = shared.state().ledger.overflow_write(pass, sw);
            if step.flush_waiting {
                *w = shared.state().spare.take();
            }
            drop(shared);
            step
        },
        |w| {
            if let Some(waiting) = w.take() {
                flush_waiting_set(waiting);
            }
        },
        |_, prefix| commit(prefix),
        |_, m, r| {
            append(manager(m), r);
        },
    );
    true
}

fn stage(m: usize, record: usize) -> bool {
    if record == 0 || !OPEN.get() || INPUT.get() != record || !SHARED.is_active() {
        return false;
    }
    let Some(manager_id) = manager_at(m) else {
        return false;
    };
    let Ok(Some(mut set)) = STAGE.try_with(Cell::take) else {
        return false;
    };
    let kept = keep(&mut set, manager_id, record);
    let _ = STAGE.try_with(|s| s.set(Some(set)));
    kept
}

fn rotated(m: usize) {
    if !SHARED.is_active() || manager_at(m) != Some(Manager::A) {
        return;
    }
    let swaps = SWAPS.load(Relaxed);
    let selectors = [selector(Manager::A), selector(Manager::B)];
    let Some(mut shared) = enter_shared(guest_id()) else {
        return;
    };
    let action = shared.state().ledger.rotated(swaps, selectors);
    let waiting = (action != Rotated::Idle).then(|| shared.state().spare.take()).flatten();
    drop(shared);
    if let Some(waiting) = waiting {
        flush_waiting_set(waiting);
    }
}

struct ReaderScope(ReaderCache);

impl ReaderScope {
    fn enter() -> Self {
        Self(READER_CACHE.replace(ReaderCache::ENTERED))
    }
}

impl Drop for ReaderScope {
    fn drop(&mut self) {
        READER_CACHE.set(self.0);
    }
}

struct InputScope(usize);

impl InputScope {
    fn enter(record: usize) -> Self {
        Self(INPUT.replace(record))
    }
}

impl Drop for InputScope {
    fn drop(&mut self) {
        INPUT.set(self.0);
    }
}

// ---------------------------------------------------------------------------
// Hooks (Win64 ABI).

extern "system" fn pass(a: usize, b: usize, c: usize, d: usize) -> usize {
    let open = guarded(open_pass).flatten();
    let r = call4(PASS_FN, a, b, c, d);
    if let Some(open) = open {
        guarded(move || close_pass(open));
    }
    r
}

extern "system" fn submit(record: usize, b: usize, c: usize, d: usize) -> usize {
    let _input = InputScope::enter(record);
    call4(SUBMIT_FN, record, b, c, d)
}

extern "system" fn route(m: usize, record: usize) -> usize {
    if guarded(|| stage(m, record)).unwrap_or(false) {
        return 0;
    }
    append(m, record)
}

extern "system" fn rotate(a: usize, b: usize, c: usize, d: usize) -> usize {
    let r = call4(ROTATE_FN, a, b, c, d);
    guarded(|| rotated(a));
    r
}

extern "system" fn swap(a: usize, b: usize, c: usize, d: usize) -> usize {
    let r = call4(SWAP_FN, a, b, c, d);
    SWAPS.fetch_add(1, Relaxed);
    r
}

extern "system" fn water_pass_outer(a: usize) -> usize {
    let scope = SHARED.is_active().then(ReaderScope::enter);
    // SAFETY: `detour` stores the trampoline with Release before patching the entry.
    let r = unsafe { std::mem::transmute::<usize, Title1>(WATER_PASS_ORIG.load(Acquire))(a) };
    drop(scope);
    r
}

extern "system" fn count_locked(m: usize) -> i32 {
    let count = count_of(m);
    if SHARED.is_active()
        && let Some(manager_id) = manager_at(m)
    {
        let mut cache = READER_CACHE.get();
        cache.record(manager_id, count);
        READER_CACHE.set(cache);
    }
    count
}

extern "system" fn count_unlocked(m: usize) -> i32 {
    let live = count_of(m);
    if !SHARED.is_active() {
        return live;
    }
    let Some(manager_id) = manager_at(m) else {
        return live;
    };
    READER_CACHE.get().resolve(manager_id, live)
}

// ---------------------------------------------------------------------------
// Verification & installation.

unsafe fn checks(base: usize, size: usize) -> Result<(), String> {
    let tls_redirected = title_tls_index().is_some_and(|i| i != 0);
    // SAFETY: bounds checked against `size`.
    checks_with(tls_redirected, |at, len| {
        at.checked_add(len)
            .filter(|&end| end <= size)
            .map(|_| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) })
    })
}

fn checks_with<'a>(
    tls_redirected: bool,
    mut bytes: impl FnMut(usize, usize) -> Option<&'a [u8]>,
) -> Result<(), String> {
    for (at, want, what) in VERIFY {
        if bytes(at, want.len()) != Some(want) {
            return Err(format!("{what} at title+{at:#x} is not as verified"));
        }
    }
    if !bytes(LOCK_TLS_LOAD_AT, LOCK_TLS_LOAD_RAW.len())
        .is_some_and(|got| tls_load_matches(got, tls_redirected))
    {
        return Err(format!("the lock's TLS load at title+{LOCK_TLS_LOAD_AT:#x} is not as verified"));
    }
    for site in sites() {
        if bytes(site.at, 5) != Some(&site.bytes[..]) || site.decoded() != site.to {
            return Err(format!(
                "the branch at title+{:#x} is not the one to title+{:#x}",
                site.at, site.to
            ));
        }
    }
    Ok(())
}

unsafe fn take_over(base: usize, site: Site, hook: usize) -> Result<(), larp_loader::DetourError> {
    // SAFETY: verified direct call/jmp site on idle image.
    unsafe {
        if site.bytes[0] == 0xE9 {
            jmp_site(base + site.at, &site.bytes, hook)
        } else {
            call_site(base + site.at, &site.bytes, hook)
        }
    }
}

unsafe fn place(base: usize) -> Result<(), larp_loader::DetourError> {
    // SAFETY: verified sites with matching Win64 hook signatures; single-threaded init.
    unsafe {
        detour(
            base + WATER_PASS_OUTER_FN,
            &WATER_PASS_DISPLACED,
            &[],
            water_pass_outer as *const () as usize,
            &WATER_PASS_ORIG,
        )?;
        take_over(base, COUNT_LOCKED_SITE, count_locked as *const () as usize)?;
        for site in COUNT_UNLOCKED_SITES {
            take_over(base, site, count_unlocked as *const () as usize)?;
        }
        take_over(base, PASS_SITE, pass as *const () as usize)?;
        for site in SUBMIT_SITES {
            take_over(base, site, submit as *const () as usize)?;
        }
        take_over(base, SWAP_SITE, swap as *const () as usize)?;
        take_over(base, ROUTE_TAIL, route as *const () as usize)?;
        take_over(base, ROTATE_TAIL, rotate as *const () as usize)
    }
}

/// # Safety
/// `base..base + size` is the mapped idle retail `1.0.2.1` title image.
pub(super) unsafe fn install(base: usize, size: usize) {
    if !enabled() {
        tracing::info!("water order: disabled via LARP_WATER_ORDER");
        return;
    }
    // SAFETY: bounds checked inside `checks`.
    if let Err(why) = unsafe { checks(base, size) } {
        tracing::warn!("water order: left out, nothing placed: {why}");
        return;
    }
    BASE.store(base, Release);
    // SAFETY: `checks(base, size)` passed above; no title thread runs yet.
    match unsafe { place(base) } {
        Ok(()) => {
            SHARED.activate();
            tracing::info!("water order: disturber writes ordered across rotation (LARP_WATER_ORDER)");
        }
        Err(e) => {
            tracing::warn!("water order: a hook could not be placed ({e}); installed hooks pass through");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_orders_early_normal_extra_and_stall_passes() {
        let mut ledger = Ledger::new();
        assert_eq!(ledger.pass_end(1, 0, 0, None), End::Native(Why::Unsynced));
        assert_eq!(ledger.rotated(0, [0, 0]), Rotated::Idle);
        // Normal pass after rotation at swap 0
        assert_eq!(ledger.pass_end(2, 0, 0, None), End::Now);
        // Early pass started at swap 1 before rotation at swap 1
        assert_eq!(ledger.pass_end(3, 1, 1, None), End::Defer);
        assert_eq!(ledger.pass_end(4, 1, 1, None), End::Native(Why::Extra));
        // Next rotation flips both selectors and replays waiting pass 3
        assert_eq!(ledger.rotated(1, [1, 1]), Rotated::Replay);
        // Stalled rotations flush waiting set and proceed directly
        assert_eq!(ledger.pass_end(5, 2, 2, None), End::Defer);
        assert_eq!(ledger.pass_end(6, 3, 3, None), End::Stalled { flush_waiting: true });
    }

    #[test]
    fn reader_cache_holds_locked_counts_only_inside_pass() {
        let mut cache = ReaderCache::IDLE;
        cache.record(Manager::A, 7);
        assert_eq!(cache.resolve(Manager::A, 3), 3);
        let mut cache = ReaderCache::ENTERED;
        cache.record(Manager::A, 7);
        assert_eq!(cache.resolve(Manager::A, 3), 7);
        assert_eq!(cache.resolve(Manager::B, 5), 5);
    }

    #[test]
    fn tls_load_accepts_raw_and_redirected_forms() {
        assert!(tls_load_matches(&LOCK_TLS_LOAD_RAW, false));
        assert!(!tls_load_matches(&LOCK_TLS_LOAD_RAW, true));
        let mut patched = [0xE8u8, 0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0];
        patched[5..9].copy_from_slice(&LOCK_TLS_LOAD_NOP4);
        assert!(tls_load_matches(&patched, true));
        assert!(!tls_load_matches(&patched, false));
    }

    #[test]
    fn all_branch_sites_decode_to_their_targets() {
        for s in sites() {
            assert_eq!(s.decoded(), s.to, "site {:#x}", s.at);
        }
    }
}
