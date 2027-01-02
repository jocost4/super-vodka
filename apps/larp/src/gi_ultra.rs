//! Ultra GI reflection ranges, adapted from aqu1nex (VODKA #533),
//! Nerr/larp-nerr f73e22b and sov87's larp-rt-ultra.
//! Each frame reset computes reciprocals of the three range lengths.
//! The unused Ultra preset ships with three zero denominators.
//!
//! The same table says at which levels reflections are traced on half the grid. Full-detail
//! reflections (`full_reflections`) take that one choice of Ultra's for the levels below it:
//! no other cost of Ultra's, no code of the title's and no shader changed. The switches were
//! found by Beer and came by way of larp-more-better and @freyandere (VODKA #5090).

use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
pub(super) const TABLE: u32 = 0x06b4_d760;

const SR_FRAME_BEGIN_RVA: usize = 0x22_AEE0;
const SR_FRAME_BEGIN_GUARD: [u8; 11] = [
    0x56, 0x53, 0x48, 0x83, 0xEC, 0x28, 0xE8, 0x75, 0xEC, 0xFF, 0xFF,
];
const SR_ACTIVE_CALL_RVA: usize = 0x22_AEE6;
const SR_ACTIVE_CALL_BYTES: [u8; 5] = [0xE8, 0x75, 0xEC, 0xFF, 0xFF];
const SR_ACTIVE_TARGET_RVA: usize = 0x22_9B60;
const SR_SPATIAL_MODE_RVA: usize = 0x6B4_DF58;

static SR_ACTIVE_ORIG: AtomicUsize = AtomicUsize::new(0);
static SR_SPATIAL_ADDR: AtomicUsize = AtomicUsize::new(0);

extern "system" fn sr_frame_begin_clear_spatial() -> u8 {
    let addr = SR_SPATIAL_ADDR.load(Ordering::Relaxed);
    if addr != 0 {
        // SAFETY: `SR_SPATIAL_ADDR` points to the title's opaque reflection
        // spatial denoiser mode byte (`0x146B4DF58`), cleared each frame while
        // full-res reflections are active so the render-size Upscale* +
        // TemporalResolveOpaque path runs instead of the half-res 8x8 filter.
        unsafe { (addr as *mut u8).write(0) };
    }
    let orig = SR_ACTIVE_ORIG.load(Ordering::Relaxed);
    if orig == 0 {
        return 0;
    }
    // SAFETY: `SR_ACTIVE_ORIG` points to the verified `0x140229B60` helper.
    let f: extern "system" fn() -> u8 = unsafe { std::mem::transmute(orig) };
    f()
}
const ROW: usize = 0x100;
pub(super) const SIZE: usize = ROW * 4;
const RANGES: [usize; 3] = [0x80, 0x90, 0xa0];
const SHIPPED: [[f32; 4]; 4] = [
    [0.5, 1.0, 0.5, 0.5],
    [0.75, 1.0, 0.75, 0.75],
    [0.0, 0.25, 0.0, 0.0],
    [1.0; 4],
];

/// Validate all twelve entries before changing the prepared copy. Use the
/// console's Medium ranges without touching Ultra's resolution or ray count.
pub(super) fn repair(table: &mut [u8]) -> bool {
    if table.len() != SIZE {
        return false;
    }
    for (row, expected) in SHIPPED.iter().enumerate() {
        for range in RANGES {
            for (word, value) in expected.iter().enumerate() {
                let at = row * ROW + range + word * 4;
                if table[at..at + 4] != value.to_le_bytes() {
                    return false;
                }
            }
        }
    }
    for range in RANGES {
        let start = ROW + range;
        table.copy_within(start..start + 16, 3 * ROW + range);
    }
    true
}

/// A level's three switches for the half grid, one for each kind of surface.
const HALF_GRID: usize = 0x20;
const HALF: [u8; 12] = [1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
const FULL: [u8; 12] = [0; 12];

/// The places in `table` to write [`FULL`] over [`HALF`]: every level below Ultra. None if a
/// level is not as shipped.
fn half_grids(table: &[u8]) -> Option<[usize; 3]> {
    let at = |row: usize| row * ROW + HALF_GRID;
    let is = |row: usize, grid: [u8; 12]| table.get(at(row)..at(row) + grid.len()) == Some(&grid[..]);
    ((0..3).all(|row| is(row, HALF)) && is(3, FULL)).then_some([at(0), at(1), at(2)])
}

/// Has reflections traced on the full grid at every level, if the option asks
/// (`full_reflections`, `LARP_FULL_REFLECTIONS`) and the title is the one we know.
///
/// # Safety
/// `base` is the title's mapped image with the hash `hash`; none of its threads runs yet.
pub(super) unsafe fn full_reflections(hash: &str, base: usize) {
    // Raw reflections have the full grid at every level already.
    if !larp_hle::settings::full_reflections() || larp_hle::beer::armed() {
        return;
    }
    if hash != BUILD {
        tracing::warn!("reflections: full detail is not known for this game version");
        return;
    }
    let start = base + TABLE as usize;
    // SAFETY: the table is in the image, by contract; nothing writes it.
    let places = half_grids(unsafe { std::slice::from_raw_parts(start as *const u8, SIZE) });
    let Some(places) = places else {
        tracing::warn!("reflections: unrecognized quality table, left as it is");
        return;
    };
    // One level alone may change: each is whole by itself.
    // SAFETY: as above.
    match places.iter().try_for_each(|at| unsafe { larp_loader::patch(start + at, &HALF, &FULL) }) {
        Ok(()) => {
            tracing::info!("reflections: full detail at every quality level");
            // SAFETY: exact retail image mapped at `base`, no title threads running yet.
            let guard_ok = unsafe {
                std::slice::from_raw_parts(
                    (base + SR_FRAME_BEGIN_RVA) as *const u8,
                    SR_FRAME_BEGIN_GUARD.len(),
                ) == SR_FRAME_BEGIN_GUARD
            };
            if guard_ok {
                SR_ACTIVE_ORIG.store(base + SR_ACTIVE_TARGET_RVA, Ordering::Relaxed);
                SR_SPATIAL_ADDR.store(base + SR_SPATIAL_MODE_RVA, Ordering::Relaxed);
                match unsafe {
                    larp_loader::call_site(
                        base + SR_ACTIVE_CALL_RVA,
                        &SR_ACTIVE_CALL_BYTES,
                        sr_frame_begin_clear_spatial as *const () as usize,
                    )
                } {
                    Ok(()) => tracing::info!(
                        "reflections: cleared half-res spatial denoiser byte per frame at title+{SR_ACTIVE_CALL_RVA:#x}"
                    ),
                    Err(e) => tracing::warn!(
                        "reflections: failed to hook pass_sr_frame_begin at title+{SR_ACTIVE_CALL_RVA:#x}: {e}"
                    ),
                }
            } else {
                tracing::warn!(
                    "reflections: unexpected pass_sr_frame_begin guard at title+{SR_FRAME_BEGIN_RVA:#x}; spatial denoiser byte left unchanged"
                );
            }
        }
        Err(e) => tracing::warn!("reflections: full detail not set at every level: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_detail_changes_only_the_half_grids_below_ultra() {
        let mut table = fixture();
        assert_eq!(half_grids(&table), None, "not as shipped");
        for row in 0..4 {
            let at = row * ROW + HALF_GRID;
            table[at..at + 12].copy_from_slice(if row < 3 { &HALF } else { &FULL });
        }
        assert_eq!(half_grids(&table), Some([0x20, 0x120, 0x220]));
        assert_eq!(half_grids(&table[..SIZE - ROW]), None);
        for row in 0..4 {
            let mut other = table;
            other[row * ROW + HALF_GRID + 4] ^= 1;
            assert_eq!(half_grids(&other), None, "level {row}");
        }
        // The ranges repaired above are elsewhere, in either order.
        assert!(repair(&mut table));
        assert_eq!(half_grids(&table), Some([0x20, 0x120, 0x220]));
    }

    #[test]
    fn sr_frame_begin_guard_matches_call_site_bytes() {
        assert_eq!(SR_ACTIVE_CALL_RVA, SR_FRAME_BEGIN_RVA + 6);
        assert_eq!(&SR_FRAME_BEGIN_GUARD[6..11], &SR_ACTIVE_CALL_BYTES);
    }

    fn fixture() -> [u8; SIZE] {
        let mut table = [0xa5; SIZE];
        for (row, values) in SHIPPED.iter().enumerate() {
            for range in RANGES {
                for (word, value) in values.iter().enumerate() {
                    let at = row * ROW + range + word * 4;
                    table[at..at + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
        }
        table
    }

    #[test]
    fn only_the_three_empty_ultra_ranges_change() {
        let mut table = fixture();
        let old = table;
        assert!(repair(&mut table));
        for offset in 0..SIZE {
            let expected = if (0x380..0x3b0).contains(&offset) {
                old[offset - 2 * ROW]
            } else {
                old[offset]
            };
            assert_eq!(table[offset], expected);
        }
        for range in RANGES {
            let at = 3 * ROW + range;
            let read = |i: usize| f32::from_le_bytes(table[i..i + 4].try_into().unwrap());
            assert_eq!((read(at + 4) - read(at)).recip(), 4.0);
        }
        let repaired = table;
        assert!(!repair(&mut table));
        assert_eq!(table, repaired);
    }

    #[test]
    fn unexpected_or_truncated_tables_remain_intact() {
        let mut table = fixture();
        assert!(!repair(&mut table[..SIZE - 1]));
        assert_eq!(table, fixture());
        for row in 0..4 {
            for range in RANGES {
                let mut table = fixture();
                table[row * ROW + range + 15] ^= 0x80;
                let before = table;
                assert!(!repair(&mut table));
                assert_eq!(table, before);
            }
        }
    }
}
