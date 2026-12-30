//! Bytecode fidelity fixes ported from PengVIn (`crates/pengvin-shader/src/hit_probes.rs`
//! and `hit_sun.rs`, GPL-3.0):
//!
//! 1. **Light probe retry (`hit_probes`, `LARP_HIT_PROBES`, default ON):**
//!    When a traced ray hits a surface that none of the 8 initial light probes can see,
//!    the title leaves the hit unlit (black patches in reflections across streets).
//!    This appends two fallback probe passes: first probes facing the surface (`1 / 2π`
//!    weight), then neighbor cells (`-1..2`).
//! 2. **Hit sun slope bias (`hit_sun`, `LARP_HIT_SUN`, default ON):**
//!    Hit-shading programs look up the sun three times (`buffer_load_dword` of the
//!    cascade slope-bias cap `0xe030_1130`). Off-screen hits sample the farthest cascade
//!    (29 cm texels), where recessed panes sit right on the title's bias limit and turn
//!    lit/shadowed in squares. Scaling the quarter slope-bias factor `0.25` to `1.25`
//!    eliminates that acne.
//! 3. **Optional finest cascade in reflections (`LARP_HIT_SUN_FINEST`, default OFF):**
//!    Has the reflection sun lookup select the finest shadow map even off-screen.
//!
//! Programs that carry a `by_hash` code rule are skipped so their hash-keyed code
//! remains unchanged.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::native::NativeProgram;

static PROBES_PATCHED: AtomicU64 = AtomicU64::new(0);
static SUN_PATCHED: AtomicU64 = AtomicU64::new(0);

/// `0.01f32`: the least weight a probe is taken at.
const LEAST: u32 = 0x3c23_d70a;
/// `0.001f32`: the weight a probe keeps for a hit it does not see.
const UNSEEN: u32 = 0x3a83_126f;
/// `1 / 2π` as inline constant (`0xf8`) and literal (`0x3e22_f983`).
const FACED: (u32, u32) = (0xf8, 0x3e22_f983);
const LITERAL: u32 = 0xff;
/// Scalar registers a weight can reside in (general SGPRs + `vcc`).
const SGPRS: u32 = 108;
/// Distance window around the probe loop's end / start in words.
const NEAR: usize = 24;

const S_BRANCH: u32 = 0xbf82_0000;
const S_CBRANCH_SCC1: u32 = 0xbf85_0000;

/// `buffer_load_dword` of the max sloped bias per cascade.
const CAP: u32 = 0xe030_1130;
/// Hit-shading programs perform exactly three sun lookups.
const LOOKUPS: usize = 3;
/// The reflection sun lookup index among the three.
const REFLECTED: usize = 1;
/// Max distance in words behind `CAP` to locate its `image_sample_c_lz`.
const REACH: usize = 200;
/// `0.25f32`: quarter sloped bias factor.
const QUARTER: u32 = 0x3e80_0000;
/// `1.25f32`: replacement sloped bias factor.
const MORE: f32 = 1.25;
const SIGN: u32 = 1 << 31;
/// Inline constant bit for the farthest cascade map.
const FARTHEST: u32 = 0x88;
const VGPR: u32 = 0x100;

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn hit_probes_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_HIT_PROBES")
            .ok()
            .and_then(|v| parse_env_bool(&v))
            .unwrap_or(true)
    })
}

fn hit_sun_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_HIT_SUN")
            .ok()
            .and_then(|v| parse_env_bool(&v))
            .unwrap_or(true)
    })
}

fn hit_sun_finest_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_HIT_SUN_FINEST")
            .ok()
            .and_then(|v| parse_env_bool(&v))
            .unwrap_or(false)
    })
}

fn target(words: &[u32], at: usize) -> Option<usize> {
    (at + 1).checked_add_signed((words[at] & 0xffff) as u16 as i16 as isize)
}

fn jump(op: u32, from: usize, to: usize) -> Option<u32> {
    let by = i16::try_from(to as i64 - from as i64 - 1).ok()?;
    Some(op | u32::from(by as u16))
}

fn only(mut found: impl Iterator<Item = usize>) -> Option<usize> {
    found.next().filter(|_| found.next().is_none())
}

/// Adds fallback rounds for a light-probe loop whose weight threshold literal is at `least`.
fn again(words: &mut Vec<u32>, least: usize) -> Option<()> {
    // s_cmp_lt_u32 probe, 8
    let count = *words.get(least + 1)?;
    let probe = count & 0x7f;
    if count != 0xbf0a_8800 | probe {
        return None;
    }
    let end = (least + 2..words.len().min(least + NEAR))
        .find(|&at| words[at] & 0xffff_0000 == S_CBRANCH_SCC1)?;
    let start = target(words, end).filter(|&start| start + NEAR < least)?;
    // s_and_saveexec of a mask into itself, skipping the probe tried before the loop.
    let tried = only((start..start + NEAR).filter(|&at| {
        let word = words[at];
        matches!(word & 0xff80_ff00, 0xbe80_3c00 | 0xbe80_2400)
            && word & 0xff == (word >> 16) & 0x7f
    }))?;
    // v_max_f32 seen, 0.001, seen
    let unseen = only((start..least).filter(|&at| {
        let word = words[at];
        let source = word & 0x1ff;
        word >> 25 == 0x10
            && (word >> 17) & 0xff == (word >> 9) & 0xff
            && (source < SGPRS || (source == LITERAL && words.get(at + 1).copied() == Some(UNSEEN)))
    }))?;

    // s_bfe_u32, s_lshr_b32, and s_and_b32 producing 0/1 steps along each axis.
    let step = |op: u32| {
        words[start..tried]
            .iter()
            .find(|&&word| word & 0xff80_ffff == op | probe)
            .map(|word| (word >> 16) & 0x7f)
    };
    let steps = [step(0x9380_ff00)?, step(0x9000_8200)?, step(0x8700_8100)?];

    let mut near = words[start..=end].to_vec();
    // s_or_saveexec: include all probes.
    near[tried - start] += 1 << 8;
    match &mut near[unseen - start..] {
        [max, literal, ..] if *max & 0x1ff == LITERAL => *literal = FACED.1,
        [max, ..] => *max = (*max & !0x1ff) | FACED.0,
        [] => return None,
    }
    // s_mul_i32 by 3 and s_add_i32 of -1 map 0/1 steps to -1/2 neighbor cells.
    let mut far = near.clone();
    let wide = steps
        .into_iter()
        .flat_map(|to| [0x9300_8300 | (to << 16) | to, 0x8100_c100 | (to << 16) | to]);
    far.splice(tried - start..tried - start, wide);
    let back = far.len() - 1;
    far[back] = jump(S_CBRANCH_SCC1, back, 0)?;
    // First fallback keeps lanes that still found nothing and continues to the second.
    let nears = near.len();
    near[nears - 1] = jump(S_CBRANCH_SCC1, 0, 2)?;
    near[least + 1 - start] = 0xbf0a_c000 | probe;

    let more = words.len();
    let mut added = Vec::new();
    let mut last = start;
    for round in [near, far] {
        added.extend([
            count,
            jump(S_CBRANCH_SCC1, more + added.len() + 1, last)?,
            0xbe80_0380 | (probe << 16),
        ]);
        last = more + added.len();
        added.extend(round);
        added.push(jump(S_BRANCH, more + added.len(), end + 1)?);
    }
    words[end] = jump(S_CBRANCH_SCC1, end, more)?;
    words[least + 1] = 0xbf0a_c000 | probe;
    words.extend(added);
    Some(())
}

fn patch_hit_probes(words: &mut Vec<u32>) -> bool {
    let weights: Vec<usize> = words
        .iter()
        .enumerate()
        .filter_map(|(at, &w)| (w == LEAST).then_some(at))
        .collect();
    if weights.is_empty() {
        return false;
    }
    let end = words.len();
    for weight in weights {
        again(words, weight);
    }
    words.len() > end
}

fn first_is_literal(word: u32) -> bool {
    word & 0x1ff == LITERAL
}

/// `image_sample_c_lz`.
fn looks_up(word: u32) -> bool {
    word >> 26 == 0x3c && (word >> 18) & 0x7f == 0x2f
}

fn scales(words: &[u32], at: usize) -> bool {
    if at < 2 {
        return false;
    }
    let [before, last] = [words[at - 2], words[at - 1]];
    match words[at] {
        // v_fmamk_f32
        w if w == QUARTER | SIGN => last >> 25 == 0x2c,
        // v_cndmask_b32 or v_mul_f32, then v_cndmask_b32 in its long form
        QUARTER => {
            first_is_literal(last) && (matches!(last >> 25, 0x01 | 0x08) || before >> 16 == 0xd501)
        }
        _ => false,
    }
}

fn sun_lookups(words: &[u32]) -> Vec<usize> {
    let caps: Vec<usize> = words
        .iter()
        .enumerate()
        .filter_map(|(at, &w)| (w == CAP).then_some(at))
        .collect();
    if caps.len() == LOOKUPS { caps } else { Vec::new() }
}

fn read_finest(words: &mut [u32], cap: usize) -> Option<()> {
    // v_cndmask_b32 picked, FARTHEST, picked, on_screen
    let (at, picked) = (cap.saturating_sub(REACH)..cap).rev().find_map(|at| {
        let (&first, &second) = (words.get(at)?, words.get(at + 1)?);
        let (at, source, own, picked) = if first >> 16 == 0xd501 {
            (at + 1, second & 0x1ff, (second >> 9) & 0x1ff, first & 0xff)
        } else if first >> 25 == 1 {
            (at, first & 0x1ff, VGPR | ((first >> 9) & 0xff), (first >> 17) & 0xff)
        } else {
            return None;
        };
        (source == FARTHEST && own == VGPR | picked).then_some((at, VGPR | picked))
    })?;
    words[at] = (words[at] & !0x1ff) | picked;
    Some(())
}

fn patch_hit_sun(words: &mut [u32], finest: bool) -> bool {
    let caps = sun_lookups(words);
    if caps.is_empty() {
        return false;
    }
    let mut changed = false;
    if finest {
        changed |= read_finest(words, caps[REFLECTED]).is_some();
    }
    for cap in caps {
        let near = cap + 2..words.len().min(cap + REACH);
        let Some(lookup) = near.clone().find(|&at| looks_up(words[at])) else {
            continue;
        };
        let factors = || (near.start..lookup).rev().filter(|&at| scales(words, at));
        let Some(at) = factors()
            .find(|&at| words[at] & SIGN != 0)
            .or_else(|| factors().next())
        else {
            continue;
        };
        words[at] = MORE.to_bits() | (words[at] & SIGN);
        changed = true;
    }
    changed
}

/// Fast zero-allocation pre-scan over little-endian GFX10 instruction words.
/// Returns `(maybe_probes, maybe_sun)`.
/// - `hit_probes::again` requires both `LEAST` (`0.01f`) and `UNSEEN` (`0.001f`).
/// - `hit_sun::sun_lookups` requires `CAP` (`0xe030_1130`) to appear exactly `LOOKUPS` (3) times.
fn scan_byte_hints(code: &[u8]) -> (bool, bool) {
    let mut has_least = false;
    let mut has_unseen = false;
    let mut cap_count = 0usize;
    for c in code.chunks_exact(4) {
        let w = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        if w == LEAST {
            has_least = true;
        } else if w == UNSEEN {
            has_unseen = true;
        } else if w == CAP {
            cap_count += 1;
        }
    }
    (has_least && has_unseen, cap_count == LOOKUPS)
}

fn active_mask_with(code: &[u8], do_probes: bool, do_sun: bool, finest: bool) -> u8 {
    if (!do_probes && !do_sun) || code.len() % 4 != 0 {
        return 0;
    }
    let (maybe_probes, maybe_sun) = scan_byte_hints(code);
    if !(do_probes && maybe_probes) && !(do_sun && maybe_sun) {
        return 0;
    }
    let mut words: Vec<u32> = code
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let mut mask = 0u8;
    if do_probes && maybe_probes && patch_hit_probes(&mut words) {
        mask |= 1;
    }
    if do_sun && maybe_sun && patch_hit_sun(&mut words, finest) {
        mask |= 2;
        if finest {
            mask |= 4;
        }
    }
    mask
}

/// Returns a bitmask of enabled `hit_fixes` patches that match `code` (0 when none match).
/// Bit 0: `hit_probes`; bit 1: `hit_sun`; bit 2: `LARP_HIT_SUN_FINEST`.
pub(super) fn active_mask(code: &[u8]) -> u8 {
    let do_probes = hit_probes_enabled();
    let do_sun = hit_sun_enabled();
    if (!do_probes && !do_sun) || code.len() % 4 != 0 {
        return 0;
    }
    let finest = do_sun && hit_sun_finest_enabled();
    active_mask_with(code, do_probes, do_sun, finest)
}

/// Applies enabled PengVIn hit-probe and hit-sun GFX10 bytecode patches before
/// translation. Skips any program governed by a `by_hash` code rule.
pub(crate) fn apply(native: &mut NativeProgram) {
    let do_probes = hit_probes_enabled();
    let do_sun = hit_sun_enabled();
    if (!do_probes && !do_sun) || native.code.len() % 4 != 0 {
        return;
    }
    let (maybe_probes, maybe_sun) = scan_byte_hints(&native.code);
    if !(do_probes && maybe_probes) && !(do_sun && maybe_sun) {
        return;
    }
    if super::by_hash::code_rules(&native.code).next().is_some() {
        return;
    }
    let finest = do_sun && hit_sun_finest_enabled();
    let words_before = native.code.len() / 4;
    let mut words: Vec<u32> = native
        .code
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let probes = do_probes && maybe_probes && patch_hit_probes(&mut words);
    let sun = do_sun && maybe_sun && patch_hit_sun(&mut words, finest);
    if probes || sun {
        let words_after = words.len();
        if probes {
            PROBES_PATCHED.fetch_add(1, Ordering::Relaxed);
        }
        if sun {
            SUN_PATCHED.fetch_add(1, Ordering::Relaxed);
        }
        eprintln!(
            "hit_fixes: patched shader bytecode probes={probes} sun={sun} finest={} words_before={words_before} words_after={words_after}",
            sun && finest
        );
        native.code = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_parser_accepts_known_values() {
        for s in ["1", "on", "ON", "true", "Yes"] {
            assert_eq!(parse_env_bool(s), Some(true), "{s}");
        }
        for s in ["0", "off", "OFF", "false", "No"] {
            assert_eq!(parse_env_bool(s), Some(false), "{s}");
        }
        for s in ["", "maybe", "2"] {
            assert_eq!(parse_env_bool(s), None, "{s}");
        }
    }

    #[test]
    fn hit_probes_rewrites_matching_loop_and_skips_non_matching() {
        // Synthetic loop matching PengVIn's pattern:
        //   probe = s3, mask = s4, seen = v5, step regs = s5, s6, s7
        let probe: u32 = 3;
        let mut words = vec![0u32; 4]; // start at index 4
        let start = words.len();
        words.push(0x9380_ff00 | (5 << 16) | probe); // s_bfe_u32 s5, s3, imm
        words.push(0x9000_8200 | (6 << 16) | probe); // s_lshr_b32 s6, s3, 2
        words.push(0x8700_8100 | (7 << 16) | probe); // s_and_b32 s7, s3, 1
        words.push(0xbe80_3c00 | (4 << 16) | 4); // s_and_saveexec_b64 s4, s4
        // Pad so start + NEAR < least.
        words.resize(start + NEAR + 2, 0xbf80_0000);
        // v_max_f32 v5, 0.001, v5
        let unseen_at = words.len();
        words.push((0x10 << 25) | (5 << 17) | (5 << 9) | LITERAL);
        words.push(UNSEEN);
        // Weight literal LEAST right before s_cmp_lt_u32 probe, 8
        let least = words.len();
        words.push(LEAST);
        words.push(0xbf0a_8800 | probe);
        // Branch back to `start`.
        let end = words.len();
        words.push(jump(S_CBRANCH_SCC1, end, start).unwrap());
        let orig_len = words.len();

        let mut non_matching = vec![0xbf80_0000u32; 16];
        assert!(!patch_hit_probes(&mut non_matching));
        assert_eq!(non_matching.len(), 16);

        assert!(patch_hit_probes(&mut words));
        assert!(words.len() > orig_len);
        // Original loop now checks probe == 0xbf0a_c000 | probe and branches to appended rounds.
        assert_eq!(words[least + 1], 0xbf0a_c000 | probe);
        assert_eq!(target(&words, end), Some(orig_len));
        // Appended near round replaces UNSEEN literal with FACED.1 (1 / 2π).
        assert!(words[orig_len..].contains(&FACED.1));
        // Appended far round emits s_mul_i32 by 3 and s_add_i32 of -1 for each step reg.
        for s in [5u32, 6, 7] {
            assert!(words[orig_len..].contains(&(0x9300_8300 | (s << 16) | s)));
            assert!(words[orig_len..].contains(&(0x8100_c100 | (s << 16) | s)));
        }
        // Original UNSEEN literal in the first pass is preserved.
        assert_eq!(words[unseen_at + 1], UNSEEN);
        // Every appended s_branch / s_cbranch_scc1 lands inside the expanded buffer.
        for at in orig_len..words.len() {
            if matches!(words[at] & 0xffff_0000, S_BRANCH | S_CBRANCH_SCC1) {
                let dest = target(&words, at).expect("valid branch target");
                assert!(dest <= words.len(), "branch at {at} -> {dest} out of bounds");
            }
        }
    }

    #[test]
    fn hit_sun_scales_all_three_lookups_and_optional_finest() {
        let build_block = |with_sign: bool, with_farthest: bool| -> Vec<u32> {
            let mut v = vec![0u32; 4];
            if with_farthest {
                // v_cndmask_b32 v2, FARTHEST, v2 (short VOP2 op 1)
                v.push((1 << 25) | (2 << 17) | (2 << 9) | FARTHEST);
            }
            v.push(CAP);
            v.push(0); // second dword of buffer_load_dword
            if with_sign {
                // v_fmamk_f32 (op 0x2c) followed by -0.25 literal
                v.push(0x2c << 25);
                v.push(QUARTER | SIGN);
            } else {
                // v_mul_f32 with literal followed by 0.25 literal
                v.push((0x08 << 25) | LITERAL);
                v.push(QUARTER);
            }
            // image_sample_c_lz
            v.push((0x3c << 26) | (0x2f << 18));
            v
        };

        // 2 lookups -> untouched
        let mut two = [build_block(true, false), build_block(false, true)].concat();
        assert!(!patch_hit_sun(&mut two, true));

        // 3 lookups -> all three QUARTER literals become 1.25 (preserving sign)
        let mut three = [
            build_block(true, false),
            build_block(false, true),
            build_block(false, false),
        ]
        .concat();
        let before = three.clone();
        assert!(patch_hit_sun(&mut three, false));
        let changed_indices: Vec<usize> = (0..three.len())
            .filter(|&i| three[i] != before[i])
            .collect();
        assert_eq!(changed_indices.len(), 3);
        assert_eq!(three[changed_indices[0]], MORE.to_bits() | SIGN);
        assert_eq!(three[changed_indices[1]], MORE.to_bits());
        assert_eq!(three[changed_indices[2]], MORE.to_bits());
        // With finest=false, FARTHEST stays untouched.
        assert!(three.iter().any(|&w| (w >> 25) == 1 && (w & 0x1ff) == FARTHEST));

        // With finest=true, the reflected (2nd) lookup replaces FARTHEST with VGPR | 2.
        let mut three_finest = before;
        assert!(patch_hit_sun(&mut three_finest, true));
        assert!(three_finest.iter().all(|&w| !((w >> 25) == 1 && (w & 0x1ff) == FARTHEST)));
        assert!(three_finest.iter().any(|&w| (w >> 25) == 1 && (w & 0x1ff) == (VGPR | 2)));
    }

    fn to_bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn make_probes_words() -> Vec<u32> {
        let probe: u32 = 3;
        let mut words = vec![0u32; 4];
        let start = words.len();
        words.push(0x9380_ff00 | (5 << 16) | probe);
        words.push(0x9000_8200 | (6 << 16) | probe);
        words.push(0x8700_8100 | (7 << 16) | probe);
        words.push(0xbe80_3c00 | (4 << 16) | 4);
        words.resize(start + NEAR + 2, 0xbf80_0000);
        words.push((0x10 << 25) | (5 << 17) | (5 << 9) | LITERAL);
        words.push(UNSEEN);
        words.push(LEAST);
        words.push(0xbf0a_8800 | probe);
        let end = words.len();
        words.push(jump(S_CBRANCH_SCC1, end, start).unwrap());
        words
    }

    fn make_sun_words() -> Vec<u32> {
        let block = |with_sign: bool| -> Vec<u32> {
            let mut v = vec![0u32; 4];
            v.push(CAP);
            v.push(0);
            if with_sign {
                v.push(0x2c << 25);
                v.push(QUARTER | SIGN);
            } else {
                v.push((0x08 << 25) | LITERAL);
                v.push(QUARTER);
            }
            v.push((0x3c << 26) | (0x2f << 18));
            v
        };
        [block(true), block(false), block(false)].concat()
    }

    #[test]
    fn scan_byte_hints_avoids_false_positives() {
        assert_eq!(scan_byte_hints(&to_bytes(&[0xbf80_0000; 8])), (false, false));
        // LEAST without UNSEEN must not trigger a probe hint.
        assert_eq!(scan_byte_hints(&to_bytes(&[LEAST, 0, CAP, CAP])), (false, false));
        assert_eq!(scan_byte_hints(&to_bytes(&make_probes_words())), (true, false));
        assert_eq!(scan_byte_hints(&to_bytes(&make_sun_words())), (false, true));
    }

    #[test]
    fn active_mask_distinguishes_probes_sun_and_finest() {
        let plain = to_bytes(&[0xbf80_0000; 8]);
        assert_eq!(active_mask_with(&plain, true, true, true), 0);

        let probes = to_bytes(&make_probes_words());
        assert_eq!(active_mask_with(&probes, true, true, false), 1);
        assert_eq!(active_mask_with(&probes, false, true, false), 0);

        let sun = to_bytes(&make_sun_words());
        assert_eq!(active_mask_with(&sun, true, true, false), 2);
        assert_eq!(active_mask_with(&sun, true, true, true), 6);
        assert_eq!(active_mask_with(&sun, true, false, true), 0);

        let mut both_words = make_probes_words();
        both_words.extend(make_sun_words());
        let both = to_bytes(&both_words);
        assert_eq!(active_mask_with(&both, true, true, false), 3);
        assert_eq!(active_mask_with(&both, true, true, true), 7);
    }
}
