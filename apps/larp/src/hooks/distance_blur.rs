//! Retail GTA 6 Series X (`1.0.2.1`) atmospheric distance-blur scaler.
//!
//! `pass_scattering_fill_cb_a` (`0x14545BFA0`) writes the two
//! `CS_IntegrateDiffusion` atmospheric distance-blur rates at offsets `+0xB5C`
//! (`0x148492BCC`) and `+0xB68` (`0x148492BD8`) of Scattering CB A (`0x148492070`,
//! length `0xD60`) each frame, then uploads it via `call 0x1452dd400` at
//! `title+0x545F66C` where `*(r8 + 8)` is the CB pointer and `*(r8 + 16)` is
//! its byte length. Scaling only those two rates leaves fog colour/density,
//! underwater blur, and depth of field completely untouched.
//!
//! Default is `1.0` (title unchanged, no hook installed). Set
//! `LARP_DISTANCE_BLUR=0.35` (or `0` / `off` for none) to sharpen distant views.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SIZE_GUARD_RVA: usize = 0x545_F63C;
const SIZE_GUARD_BYTES: [u8; 8] = [0x49, 0xC7, 0x40, 0x10, 0x60, 0x0D, 0x00, 0x00]; // mov qword ptr [r8+0x10], 0xd60
const UPLOAD_CALL_RVA: usize = 0x545_F66C;
const UPLOAD_CALL_BYTES: [u8; 5] = [0xE8, 0x8F, 0xDD, 0xE7, 0xFF]; // call 0x1452dd400
const UPLOAD_TARGET_RVA: usize = 0x52D_D400;

const DIFFUSION_RATE_A_OFF: usize = 0xB5C;
const DIFFUSION_RATE_B_OFF: usize = 0xB68;
const MIN_CB_LEN: usize = 0xB6C;
const MAX_CB_LEN: usize = 0x4000;

static ORIGINAL_UPLOAD: AtomicUsize = AtomicUsize::new(0);
static SCALE_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

fn parse_scale(val: Option<&str>) -> f32 {
    let Some(raw) = val else { return 1.0 };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 1.0;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "off" | "false" | "no" => 0.0,
        "on" | "true" | "default" => 1.0,
        _ => match trimmed.parse::<f32>() {
            Ok(v) if v.is_finite() => v.clamp(0.0, 1.0),
            _ => 1.0,
        },
    }
}

fn scale_diffusion_cb(cb: &mut [u8], scale: f32) -> bool {
    if cb.len() < MIN_CB_LEN {
        return false;
    }
    for off in [DIFFUSION_RATE_A_OFF, DIFFUSION_RATE_B_OFF] {
        let cur = f32::from_le_bytes(cb[off..off + 4].try_into().unwrap());
        if cur.is_finite() {
            cb[off..off + 4].copy_from_slice(&(cur * scale).to_le_bytes());
        }
    }
    true
}

extern "system" fn upload_cb_a_hook(rcx: usize, rdx: usize, r8: usize, r9: usize) -> usize {
    let scale = f32::from_bits(SCALE_BITS.load(Ordering::Relaxed));
    if r8 != 0 && scale != 1.0 {
        // SAFETY: `r8` is the upload descriptor initialized right before this call site:
        // `[r8 + 8]` holds the CB A pointer and `[r8 + 16]` holds its byte length (`0xD60`).
        unsafe {
            let cb_ptr = *((r8 + 8) as *const usize);
            let cb_len = *((r8 + 16) as *const usize);
            if cb_ptr != 0 && (MIN_CB_LEN..=MAX_CB_LEN).contains(&cb_len) {
                let slice = std::slice::from_raw_parts_mut(cb_ptr as *mut u8, cb_len);
                let _ = scale_diffusion_cb(slice, scale);
            }
        }
    }
    let orig = ORIGINAL_UPLOAD.load(Ordering::Relaxed);
    if orig == 0 {
        return 0;
    }
    // SAFETY: `ORIGINAL_UPLOAD` points to the verified `0x1452DD400` upload routine.
    let f: extern "system" fn(usize, usize, usize, usize) -> usize =
        unsafe { std::mem::transmute(orig) };
    f(rcx, rdx, r8, r9)
}

pub(super) fn install(blake3_hex: &str, base: usize) {
    let scale = parse_scale(std::env::var("LARP_DISTANCE_BLUR").ok().as_deref());
    if (scale - 1.0).abs() <= f32::EPSILON {
        return;
    }
    if !BUILD.eq_ignore_ascii_case(blake3_hex) {
        return;
    }
    // SAFETY: exact retail image mapped at `base` before title execution starts.
    let size_ok = unsafe {
        std::slice::from_raw_parts((base + SIZE_GUARD_RVA) as *const u8, SIZE_GUARD_BYTES.len())
            == SIZE_GUARD_BYTES
    };
    let call_ok = unsafe {
        std::slice::from_raw_parts((base + UPLOAD_CALL_RVA) as *const u8, UPLOAD_CALL_BYTES.len())
            == UPLOAD_CALL_BYTES
    };
    if !size_ok || !call_ok {
        tracing::warn!(
            size_ok,
            call_ok,
            "distance_blur: unexpected scattering CB upload site, leaving distance blur unchanged"
        );
        return;
    }
    ORIGINAL_UPLOAD.store(base + UPLOAD_TARGET_RVA, Ordering::Relaxed);
    SCALE_BITS.store(scale.to_bits(), Ordering::Relaxed);
    // SAFETY: guard bytes verified above and no title threads run yet.
    match unsafe {
        larp_loader::call_site(
            base + UPLOAD_CALL_RVA,
            &UPLOAD_CALL_BYTES,
            upload_cb_a_hook as *const () as usize,
        )
    } {
        Ok(()) => tracing::info!(
            scale,
            "distance_blur: scaling scattering CB diffusion rates (+0xB5C/+0xB68) via LARP_DISTANCE_BLUR"
        ),
        Err(e) => tracing::warn!(
            "distance_blur: failed to hook scattering CB upload at title+{UPLOAD_CALL_RVA:#x}: {e}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scale_handles_keywords_bounds_and_invalid_values() {
        assert_eq!(parse_scale(None), 1.0);
        assert_eq!(parse_scale(Some("")), 1.0);
        assert_eq!(parse_scale(Some("  ")), 1.0);
        assert_eq!(parse_scale(Some("off")), 0.0);
        assert_eq!(parse_scale(Some("FALSE ")), 0.0);
        assert_eq!(parse_scale(Some("no")), 0.0);
        assert_eq!(parse_scale(Some("on")), 1.0);
        assert_eq!(parse_scale(Some("true")), 1.0);
        assert_eq!(parse_scale(Some("default")), 1.0);
        assert!((parse_scale(Some("0.35")) - 0.35).abs() < 1e-6);
        assert_eq!(parse_scale(Some("-0.5")), 0.0);
        assert_eq!(parse_scale(Some("2.5")), 1.0);
        assert_eq!(parse_scale(Some("NaN")), 1.0);
        assert_eq!(parse_scale(Some("inf")), 1.0);
        assert_eq!(parse_scale(Some("garbage")), 1.0);
    }

    #[test]
    fn scale_diffusion_cb_scales_exact_offsets_only() {
        let mut short = vec![0xAAu8; MIN_CB_LEN - 1];
        assert!(!scale_diffusion_cb(&mut short, 0.5));
        assert!(short.iter().all(|&b| b == 0xAA));

        let mut cb = vec![0x11u8; 0xD60];
        cb[DIFFUSION_RATE_A_OFF..DIFFUSION_RATE_A_OFF + 4].copy_from_slice(&2.0f32.to_le_bytes());
        cb[DIFFUSION_RATE_B_OFF..DIFFUSION_RATE_B_OFF + 4].copy_from_slice(&4.0f32.to_le_bytes());
        cb[DIFFUSION_RATE_A_OFF - 4..DIFFUSION_RATE_A_OFF].copy_from_slice(&9.0f32.to_le_bytes());
        cb[DIFFUSION_RATE_A_OFF + 4..DIFFUSION_RATE_A_OFF + 8].copy_from_slice(&7.0f32.to_le_bytes());

        assert!(scale_diffusion_cb(&mut cb, 0.25));
        let read = |buf: &[u8], off: usize| f32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        assert_eq!(read(&cb, DIFFUSION_RATE_A_OFF), 0.5);
        assert_eq!(read(&cb, DIFFUSION_RATE_B_OFF), 1.0);
        assert_eq!(read(&cb, DIFFUSION_RATE_A_OFF - 4), 9.0);
        assert_eq!(read(&cb, DIFFUSION_RATE_A_OFF + 4), 7.0);
        assert_eq!(cb[0], 0x11);
        assert_eq!(cb[0xD5F], 0x11);

        let nan_bits = f32::NAN.to_bits();
        cb[DIFFUSION_RATE_A_OFF..DIFFUSION_RATE_A_OFF + 4].copy_from_slice(&nan_bits.to_le_bytes());
        cb[DIFFUSION_RATE_B_OFF..DIFFUSION_RATE_B_OFF + 4]
            .copy_from_slice(&f32::INFINITY.to_le_bytes());
        assert!(scale_diffusion_cb(&mut cb, 0.0));
        assert_eq!(
            u32::from_le_bytes(cb[DIFFUSION_RATE_A_OFF..DIFFUSION_RATE_A_OFF + 4].try_into().unwrap()),
            nan_bits
        );
        assert!(read(&cb, DIFFUSION_RATE_B_OFF).is_infinite());
    }
}
