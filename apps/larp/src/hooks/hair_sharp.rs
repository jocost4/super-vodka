//! Retail GTA 6 Series X (`1.0.2.1`) sharp hair patch for DLSS.
//!
//! In `VS_HairStrandGeometry_*` (`shaders.rpf@0x1fd3229`), root constant
//! `s12 >> 16` holds an fp16 minimum pixel-width factor multiplied by
//! `1/256 * dist`, clamping strand diameter `v12 = max(actual, v7)` and setting
//! `TEXCOORD6 = saturate(actual / v7)`. `PS_HairStrandVBuffer` then runs
//! stochastic IGN discard (`if (tc6 < ign) discard;`).
//!
//! The title's two CPU hair draw paths (`title+0x3296bd9` and `title+0x4ffcee5`)
//! multiply `tan(fov_y / 2)` by `1024.0f` (`title+0x615cb30`), producing a
//! 2.0-pixel floor (`1024 / 256 = 4 * tan / H = 2px`) that halves `tc6` and
//! leaves hair stippled/grainy under DLSS. Afterward, `pass_postfx_chain_q`
//! (`title+0x17bf095`) runs `TiledHairBlur` (`title+0x07a0610`) post-upscale.
//!
//! When DLSS is active (default), this patch redirects both `1024.0f`
//! multiplies to the existing `512.0f` constant (`title+0x615e540`) for a
//! 1.0-pixel minimum strand width and bypasses post-upscale `TiledHairBlur`
//! cleanly via `jmp +0x4A` to its epilogue (`title+0x07a066b`).
//!
//! `LARP_HAIR_SHARP`:
//! - Unset / `1` / `on` / `true` / `yes` / `auto`: enabled when DLSS is selected.
//! - `force`: enabled regardless of upscaler.
//! - `0` / `off` / `false` / `no`: disabled (console 2px + blur).

const FLOAT_1024_RVA: usize = 0x0615_CB30;
const FLOAT_512_RVA: usize = 0x0615_E540;

// `vmulss xmm0, xmm0, dword ptr [rip + disp32]`
const STRAND_WIDTH_MAIN_RVA: usize = 0x0329_6BD9;
const OLD_MAIN: [u8; 8] = [0xC5, 0xFA, 0x59, 0x05, 0x4F, 0x5F, 0xEC, 0x02];
const NEW_MAIN: [u8; 8] = [0xC5, 0xFA, 0x59, 0x05, 0x5F, 0x79, 0xEC, 0x02];

const STRAND_WIDTH_DIRECT_RVA: usize = 0x04FF_CEE5;
const OLD_DIRECT: [u8; 8] = [0xC5, 0xFA, 0x59, 0x05, 0x43, 0xFC, 0x15, 0x01];
const NEW_DIRECT: [u8; 8] = [0xC5, 0xFA, 0x59, 0x05, 0x53, 0x16, 0x16, 0x01];

const BLUR_CONTEXT_RVA: usize = 0x007A_0610;
const BLUR_PATCH_RVA: usize = BLUR_CONTEXT_RVA + 15; // 0x007A_061F
const EXPECTED_BLUR_CONTEXT: [u8; 17] = [
    0x56, 0x48, 0x83, 0xEC, 0x30, // push rsi; sub rsp, 0x30
    0x48, 0x89, 0xCE,             // mov rsi, rcx
    0xE8, 0x63, 0x00, 0x00, 0x00, // call 0x1407a0680
    0x84, 0xC0,                   // test al, al
    0x75, 0x4A,                   // jne 0x1407a066b <-- BLUR_PATCH_RVA
];
const OLD_BLUR: [u8; 2] = [0x75, 0x4A];
const NEW_BLUR: [u8; 2] = [0xEB, 0x4A];

fn should_apply(raw: Option<&str>, dlss_active: bool) -> bool {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => false,
        Some("force") => true,
        _ => dlss_active,
    }
}

pub(super) fn install(hash: &str, base: usize) {
    let raw = std::env::var("LARP_HAIR_SHARP").ok();
    let dlss_active = larp_hle::dlss::dlss_selected();
    if !should_apply(raw.as_deref(), dlss_active) {
        if matches!(
            raw.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("0" | "off" | "false" | "no")
        ) {
            tracing::info!("hair sharp: disabled (LARP_HAIR_SHARP)");
        } else {
            tracing::debug!("hair sharp: leaving console 2px + blur (DLSS not active)");
        }
        return;
    }
    if !super::WATCHDOG_BUILD.eq_ignore_ascii_case(hash) {
        tracing::debug!("hair sharp: unavailable for this build");
        return;
    }

    // SAFETY: exact retail image mapped at `base` before title execution starts.
    unsafe {
        let f1024 = f32::from_le_bytes(*((base + FLOAT_1024_RVA) as *const [u8; 4]));
        let f512 = f32::from_le_bytes(*((base + FLOAT_512_RVA) as *const [u8; 4]));
        if f1024 != 1024.0 || f512 != 512.0 {
            tracing::warn!(
                f1024,
                f512,
                "hair sharp: unexpected float constants, leaving hair unchanged"
            );
            return;
        }
        let main_actual = std::slice::from_raw_parts((base + STRAND_WIDTH_MAIN_RVA) as *const u8, OLD_MAIN.len());
        let direct_actual = std::slice::from_raw_parts((base + STRAND_WIDTH_DIRECT_RVA) as *const u8, OLD_DIRECT.len());
        let blur_actual = std::slice::from_raw_parts((base + BLUR_CONTEXT_RVA) as *const u8, EXPECTED_BLUR_CONTEXT.len());
        if main_actual != OLD_MAIN || direct_actual != OLD_DIRECT || blur_actual != EXPECTED_BLUR_CONTEXT {
            tracing::warn!("hair sharp: unexpected instruction context, leaving hair unchanged");
            return;
        }

        if let Err(e) = larp_loader::patch(base + STRAND_WIDTH_MAIN_RVA, &OLD_MAIN, &NEW_MAIN) {
            tracing::warn!("hair sharp: failed main strand-width patch: {e}");
            return;
        }
        if let Err(e) = larp_loader::patch(base + STRAND_WIDTH_DIRECT_RVA, &OLD_DIRECT, &NEW_DIRECT) {
            let _ = larp_loader::patch(base + STRAND_WIDTH_MAIN_RVA, &NEW_MAIN, &OLD_MAIN);
            tracing::warn!("hair sharp: failed direct strand-width patch (rolled back): {e}");
            return;
        }
        if let Err(e) = larp_loader::patch(base + BLUR_PATCH_RVA, &OLD_BLUR, &NEW_BLUR) {
            let _ = larp_loader::patch(base + STRAND_WIDTH_DIRECT_RVA, &NEW_DIRECT, &OLD_DIRECT);
            let _ = larp_loader::patch(base + STRAND_WIDTH_MAIN_RVA, &NEW_MAIN, &OLD_MAIN);
            tracing::warn!("hair sharp: failed TiledHairBlur bypass patch (rolled back): {e}");
            return;
        }
    }

    tracing::info!(
        "hair sharp: patched 1px strand width (1024->512) and bypassed post-upscale TiledHairBlur for DLSS (LARP_HAIR_SHARP)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rip_target(rva: usize, insn: &[u8; 8]) -> usize {
        let disp = i32::from_le_bytes(insn[4..8].try_into().unwrap()) as isize;
        (rva as isize + 8 + disp) as usize
    }

    #[test]
    fn rip_relative_targets_match_float_constants() {
        assert_eq!(rip_target(STRAND_WIDTH_MAIN_RVA, &OLD_MAIN), FLOAT_1024_RVA);
        assert_eq!(rip_target(STRAND_WIDTH_MAIN_RVA, &NEW_MAIN), FLOAT_512_RVA);
        assert_eq!(rip_target(STRAND_WIDTH_DIRECT_RVA, &OLD_DIRECT), FLOAT_1024_RVA);
        assert_eq!(rip_target(STRAND_WIDTH_DIRECT_RVA, &NEW_DIRECT), FLOAT_512_RVA);
    }

    #[test]
    fn blur_patch_targets_clean_epilogue() {
        assert_eq!(BLUR_PATCH_RVA, BLUR_CONTEXT_RVA + 15);
        assert_eq!(&EXPECTED_BLUR_CONTEXT[15..17], &OLD_BLUR);
        assert_eq!(NEW_BLUR[0], 0xEB);
        assert_eq!(NEW_BLUR[1], OLD_BLUR[1]);
        assert_eq!(BLUR_PATCH_RVA + 2 + NEW_BLUR[1] as usize, 0x007A_066B);
    }

    #[test]
    fn policy_respects_dlss_off_and_force() {
        for raw in [None, Some(""), Some("1"), Some("on"), Some("true"), Some("yes"), Some("auto")] {
            assert!(should_apply(raw, true), "expected true for {raw:?} with DLSS");
            assert!(!should_apply(raw, false), "expected false for {raw:?} without DLSS");
        }
        for raw in [Some("0"), Some("off"), Some("OFF"), Some(" false "), Some("No")] {
            assert!(!should_apply(raw, true), "expected false for {raw:?} with DLSS");
            assert!(!should_apply(raw, false), "expected false for {raw:?} without DLSS");
        }
        assert!(should_apply(Some("force"), false));
        assert!(should_apply(Some(" FORCE "), true));
    }
}
