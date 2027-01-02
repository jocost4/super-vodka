//! Retail GTA 6 Series X (`1.0.2.1`) GI probe RNG wrap patch.
//!
//! At `title+0x0022A4A0`, the frame update resets the GI probe ray RNG index
//! with `mov edx, 31` (`0x1F`) when the flag returned by `0x52053D0` is 0,
//! causing the probe noise sequence to repeat every 32 frames. That periodic
//! wrap shows up as visible pulsing/flicker in interiors and on shelves when
//! the camera holds still. Widening the mask to `65535` (`0xFFFF`, matching
//! the alternate branch `mov r8d, 0xFFFF` loaded right above) gives a
//! 65,536-frame cycle without altering shader code or console lighting math.
//!
//! Enabled by default; set `LARP_GI_SEED_65K=0` (or `off`/`false`/`no`) to
//! restore the console's 32-frame wrap for A/B comparison.

const CONTEXT_RVA: usize = 0x0022_A49A;
const PATCH_RVA: usize = CONTEXT_RVA + 6; // 0x0022_A4A0
const EXPECTED_CONTEXT: [u8; 19] = [
    0x41, 0xB8, 0xFF, 0xFF, 0x00, 0x00, // mov r8d, 0x0000FFFF
    0xBA, 0x1F, 0x00, 0x00, 0x00,       // mov edx, 0x0000001F  <-- PATCH_RVA
    0xFF, 0xC1,                         // inc ecx
    0x84, 0xC0,                         // test al, al
    0x41, 0x0F, 0x45, 0xD0,             // cmovne edx, r8d
];
const OLD_INSN: [u8; 5] = [0xBA, 0x1F, 0x00, 0x00, 0x00];
const NEW_INSN: [u8; 5] = [0xBA, 0xFF, 0xFF, 0x00, 0x00];

fn enabled(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

pub(super) fn install(hash: &str, base: usize) {
    if !enabled(std::env::var("LARP_GI_SEED_65K").ok().as_deref()) {
        tracing::info!("gi seed: 65k probe seed disabled (LARP_GI_SEED_65K)");
        return;
    }
    if !super::WATCHDOG_BUILD.eq_ignore_ascii_case(hash) {
        tracing::debug!("gi seed: 65k probe seed unavailable for this build");
        return;
    }
    // SAFETY: exact retail image mapped at `base` before title execution starts.
    let actual = unsafe { std::slice::from_raw_parts((base + CONTEXT_RVA) as *const u8, EXPECTED_CONTEXT.len()) };
    if actual != EXPECTED_CONTEXT {
        tracing::warn!(
            rva = format_args!("{CONTEXT_RVA:#x}"),
            "gi seed: unexpected instruction context, leaving 32-frame probe seed unchanged"
        );
        return;
    }
    // SAFETY: context bytes verified above; patch writes 5 bytes atomically
    // before any title threads run and re-verifies OLD_INSN.
    match unsafe { larp_loader::patch(base + PATCH_RVA, &OLD_INSN, &NEW_INSN) } {
        Ok(()) => tracing::info!("gi seed: patched 32-frame probe RNG wrap -> 65536 frames at title+{PATCH_RVA:#x}"),
        Err(e) => tracing::warn!("gi seed: failed to patch probe RNG wrap at title+{PATCH_RVA:#x}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_defaults_on_and_honors_off_words() {
        for raw in [None, Some(""), Some("1"), Some("on"), Some("true"), Some("yes"), Some("maybe")] {
            assert!(enabled(raw), "expected enabled for {raw:?}");
        }
        for raw in [Some("0"), Some("off"), Some("OFF"), Some(" false "), Some("No")] {
            assert!(!enabled(raw), "expected disabled for {raw:?}");
        }
    }

    #[test]
    fn patch_site_matches_expected_context() {
        assert_eq!(PATCH_RVA, CONTEXT_RVA + 6);
        assert_eq!(&EXPECTED_CONTEXT[6..11], &OLD_INSN);
        assert_eq!(OLD_INSN.len(), NEW_INSN.len());
        assert_eq!(NEW_INSN[0], 0xBA);
        assert_eq!(u32::from_le_bytes(NEW_INSN[1..5].try_into().unwrap()), 0xFFFF);
    }
}
