//! Retail GTA 6 Series X (`1.0.2.1`) timecycle colour-grading toggle.
//!
//! When disabled (`LARP_COLOUR_GRADING=0`), drops the two timecycle grading
//! requests issued from `pass_postfx_params_update` (`0x14162DDB0`):
//! - tint/saturation request (`call 0x140987080` at `title+0x162F063`)
//! - white-balance/colour-wheels request (`call 0x141F8E190` at `title+0x163004B`)
//! and zeroes the two rod-vision blue tint weights written at `+0x10` and
//! `+0x14` by `postfx_low_light_fill` (`title+0x25F2A30`). ACES tone mapping,
//! photo mode, and scripted post-FX layers stay untouched.
//!
//! Default is ON (zero overhead when enabled).

use std::sync::atomic::{AtomicUsize, Ordering};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const TINT_CALL_RVA: usize = 0x162_F063;
const TINT_CALL_BYTES: [u8; 5] = [0xE8, 0x18, 0x80, 0x35, 0xFF]; // call 0x140987080
const WHEEL_CALL_RVA: usize = 0x163_004B;
const WHEEL_CALL_BYTES: [u8; 5] = [0xE8, 0x40, 0xE1, 0x95, 0x00]; // call 0x141f8e190
const LOW_LIGHT_RVA: usize = 0x25F_2A30;
const LOW_LIGHT_ENTRY: [u8; 15] = [
    0xC5, 0xF8, 0x28, 0x02,       // vmovaps xmm0, [rdx]
    0xC5, 0xF8, 0x13, 0x01,       // vmovlps [rcx], xmm0
    0xC4, 0xE3, 0x79, 0x17, 0x41, 0x08, 0x02, // vextractps [rcx+0x8], xmm0, 2
];

static ORIGINAL_LOW_LIGHT: AtomicUsize = AtomicUsize::new(0);

fn parse_enabled(val: Option<&str>) -> bool {
    !matches!(
        val.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

fn zero_low_light_weights(out: &mut [u8]) -> bool {
    if out.len() < 0x18 {
        return false;
    }
    out[0x10..0x14].copy_from_slice(&0.0f32.to_le_bytes());
    out[0x14..0x18].copy_from_slice(&0.0f32.to_le_bytes());
    true
}

extern "system" fn noop_grading_request(_a: usize, _b: usize, _c: usize, _d: usize) {}

extern "system" fn low_light_fill_hook(out: *mut u8, color: usize, weights: usize) {
    let orig = ORIGINAL_LOW_LIGHT.load(Ordering::Relaxed);
    if orig != 0 {
        // SAFETY: `ORIGINAL_LOW_LIGHT` is the trampoline for verified `0x1425F2A30`.
        let f: extern "system" fn(*mut u8, usize, usize) = unsafe { std::mem::transmute(orig) };
        f(out, color, weights);
    }
    if !out.is_null() {
        // SAFETY: `postfx_low_light_fill` writes a `0x18`-byte struct at `out`.
        let slice = unsafe { std::slice::from_raw_parts_mut(out, 0x18) };
        let _ = zero_low_light_weights(slice);
    }
}

pub(super) fn install(blake3_hex: &str, base: usize) {
    if parse_enabled(std::env::var("LARP_COLOUR_GRADING").ok().as_deref()) {
        return;
    }
    if !BUILD.eq_ignore_ascii_case(blake3_hex) {
        return;
    }
    // Pre-verify all three byte guards before patching any site.
    // SAFETY: exact retail image mapped at `base` before title execution starts.
    let tint_ok = unsafe {
        std::slice::from_raw_parts((base + TINT_CALL_RVA) as *const u8, TINT_CALL_BYTES.len())
            == TINT_CALL_BYTES
    };
    let wheel_ok = unsafe {
        std::slice::from_raw_parts((base + WHEEL_CALL_RVA) as *const u8, WHEEL_CALL_BYTES.len())
            == WHEEL_CALL_BYTES
    };
    let low_light_ok = unsafe {
        std::slice::from_raw_parts((base + LOW_LIGHT_RVA) as *const u8, LOW_LIGHT_ENTRY.len())
            == LOW_LIGHT_ENTRY
    };
    if !tint_ok || !wheel_ok || !low_light_ok {
        tracing::warn!(
            tint_ok,
            wheel_ok,
            low_light_ok,
            "colour_grading: unexpected code bytes, leaving colour grading enabled"
        );
        return;
    }
    // SAFETY: all three guards verified above and no title threads run yet.
    let res = unsafe {
        larp_loader::call_site(
            base + TINT_CALL_RVA,
            &TINT_CALL_BYTES,
            noop_grading_request as *const () as usize,
        )
        .and_then(|()| {
            larp_loader::call_site(
                base + WHEEL_CALL_RVA,
                &WHEEL_CALL_BYTES,
                noop_grading_request as *const () as usize,
            )
        })
        .and_then(|()| {
            larp_loader::detour(
                base + LOW_LIGHT_RVA,
                &LOW_LIGHT_ENTRY,
                &[],
                low_light_fill_hook as *const () as usize,
                &ORIGINAL_LOW_LIGHT,
            )
        })
    };
    match res {
        Ok(()) => tracing::info!(
            "colour_grading: disabled timecycle grading and low-light tint via LARP_COLOUR_GRADING=0"
        ),
        Err(e) => tracing::warn!("colour_grading: failed to install hooks: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_enabled_defaults_on_and_honors_off_words() {
        for raw in [None, Some(""), Some("1"), Some("on"), Some("true")] {
            assert!(parse_enabled(raw), "expected enabled for {raw:?}");
        }
        for raw in [Some("0"), Some("off"), Some(" OFF "), Some("false"), Some("No")] {
            assert!(!parse_enabled(raw), "expected disabled for {raw:?}");
        }
    }

    #[test]
    fn zero_low_light_weights_clears_only_weights_and_checks_len() {
        let mut short = [0x5Au8; 0x17];
        assert!(!zero_low_light_weights(&mut short));
        assert!(short.iter().all(|&b| b == 0x5A));

        let mut buf = [0xCCu8; 0x18];
        buf[0x10..0x14].copy_from_slice(&0.15f32.to_le_bytes());
        buf[0x14..0x18].copy_from_slice(&0.85f32.to_le_bytes());
        assert!(zero_low_light_weights(&mut buf));
        assert!(buf[..0x10].iter().all(|&b| b == 0xCC));
        assert_eq!(&buf[0x10..0x18], &[0u8; 8]);
    }
}
