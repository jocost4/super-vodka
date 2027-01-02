//! Retail GTA 6 Series X (`1.0.2.1`) screen-space reflection RNG wrap patch.
//!
//! At `title+0x0022AF90`, `pass_sr_frame_begin` (`0x14022AEE0`) resets the
//! reflection RNG frame counter mask with `mov edx, 63` (`0x3F`) when DLSS
//! Ray Reconstruction is off (`al == 0`), wrapping the noise sequence every
//! 64 frames. That short periodic wrap shows up as repeating shimmer/flicker
//! on glossy floors and mirrors. Widening the mask to `65535` (`0xFFFF`,
//! matching the alternate branch `mov r8d, 0xFFFF` loaded right above) gives
//! a 65,536-frame cycle without altering shader code or console lighting math.
//!
//! Enabled by default; set `LARP_SR_SEED_65K=0` (or `off`/`false`/`no`) to
//! restore the console's 64-frame wrap for A/B comparison.

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const GUARD_RVA: usize = 0x22_AF8A;
const GUARD_BYTES: [u8; 11] = [
    0x41, 0xB8, 0xFF, 0xFF, 0x00, 0x00, // mov r8d, 0x0000FFFF
    0xBA, 0x3F, 0x00, 0x00, 0x00,       // mov edx, 0x0000003F  <-- PATCH_RVA
];
const PATCH_RVA: usize = 0x22_AF90;
const OLD_BYTES: [u8; 5] = [0xBA, 0x3F, 0x00, 0x00, 0x00];
const NEW_BYTES: [u8; 5] = [0xBA, 0xFF, 0xFF, 0x00, 0x00];

fn parse_enabled(val: Option<&str>) -> bool {
    !matches!(
        val.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

pub(super) fn install(blake3_hex: &str, base: usize) {
    if !parse_enabled(std::env::var("LARP_SR_SEED_65K").ok().as_deref()) {
        tracing::info!("sr_seed: disabled via LARP_SR_SEED_65K");
        return;
    }
    if !BUILD.eq_ignore_ascii_case(blake3_hex) {
        return;
    }
    // SAFETY: exact retail image mapped at `base` before title execution starts.
    let actual = unsafe { std::slice::from_raw_parts((base + GUARD_RVA) as *const u8, GUARD_BYTES.len()) };
    if actual != GUARD_BYTES {
        tracing::warn!(
            rva = format_args!("{GUARD_RVA:#x}"),
            "sr_seed: unexpected instruction context, leaving 64-frame reflection RNG wrap unchanged"
        );
        return;
    }
    // SAFETY: context bytes verified above; patch writes 5 bytes before any title
    // threads run and re-verifies OLD_BYTES.
    match unsafe { larp_loader::patch(base + PATCH_RVA, &OLD_BYTES, &NEW_BYTES) } {
        Ok(()) => tracing::info!(
            "sr_seed: patched 64-frame reflection RNG wrap -> 65536 frames at title+{PATCH_RVA:#x}"
        ),
        Err(e) => tracing::warn!(
            "sr_seed: failed to patch reflection RNG wrap at title+{PATCH_RVA:#x}: {e}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_enabled_defaults_on_and_honors_off_words() {
        for raw in [None, Some(""), Some("1"), Some("on"), Some("true"), Some("yes")] {
            assert!(parse_enabled(raw), "expected enabled for {raw:?}");
        }
        for raw in [Some("0"), Some("off"), Some("OFF "), Some("false"), Some("No")] {
            assert!(!parse_enabled(raw), "expected disabled for {raw:?}");
        }
    }

    #[test]
    fn patch_bytes_match_guard_and_encode_65535() {
        assert_eq!(PATCH_RVA, GUARD_RVA + 6);
        assert_eq!(&GUARD_BYTES[6..11], &OLD_BYTES);
        assert_eq!(NEW_BYTES[0], 0xBA);
        assert_eq!(u32::from_le_bytes(NEW_BYTES[1..5].try_into().unwrap()), 0xFFFF);
    }
}
