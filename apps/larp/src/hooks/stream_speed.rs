//! Limit only the rising-band decision. The motion threshold is shared
//! with other streaming policies and must stay untouched. Credit for the
//! speed-limit idea goes to Jarvis-69 and the bogdy fork.

use larp_hle::modules::dstorage::score;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Title,
    Soft,
    Fine,
    Off,
    #[cfg(feature = "diagnostics")]
    Force,
}

impl Rule {
    fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("soft") => Self::Soft,
            Some("fine") => Self::Fine,
            Some("off") => Self::Off,
            #[cfg(feature = "diagnostics")]
            Some("force") => Self::Force,
            _ => Self::Title,
        }
    }

    fn applies(self, wanted: u8, current: u8, at_speed: impl FnOnce() -> bool) -> bool {
        #[cfg(feature = "diagnostics")]
        let forced = self == Self::Force;
        #[cfg(not(feature = "diagnostics"))]
        let forced = false;
        wanted > current && self != Self::Off && (forced || at_speed())
    }

    fn limit(self, wanted: u8, current: u8, large: bool, side: bool, pressure: u32, age_us: u64) -> u8 {
        if pressure == 0 && age_us <= 25_000 {
            match self {
                Self::Soft => return wanted.min(if large { 3 } else { 2 }),
                Self::Fine => return wanted,
                _ => {}
            }
        }
        let title = if !large { 0 } else if side { 1 } else { wanted.min(2) };
        // A transient backlog can postpone an upgrade, but must not undo
        // the preceding soft/fine upgrade and force another load on recovery.
        if matches!(self, Self::Soft | Self::Fine) { title.max(current) } else { title }
    }
}

/// Spread the driving-speed throttle transition over [limit, 1.2 * limit)
/// per object using Knuth multiplicative hashing so nearby assets don't
/// pop simultaneously at the exact speed threshold.
#[inline]
fn on_ramp(object: usize, speed: f32, limit: f32) -> bool {
    const RAMP_SCALE: f32 = 0.2 / 16_777_216.0;
    let hash24 = if object == 0 {
        8_388_608.0f32 // 0.5 * 2^24
    } else {
        (((object as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15)) >> 40) as f32
    };
    speed >= (hash24 * RAMP_SCALE).mul_add(limit, limit)
}

static MOTION: OnceLock<(usize, Rule)> = OnceLock::new();

#[inline]
fn driving_state(state: usize) -> (bool, f32, f32) {
    // SAFETY: the exact build's mapped motion globals, naturally aligned.
    unsafe {
        let vehicle = ((state + 0x1d) as *const u8).read_volatile() == 1;
        let speed = (state + 0x10) as *const f32;
        let limit = (state + 0x30) as *const f32;
        (vehicle, speed.read_volatile(), limit.read_volatile())
    }
}

fn driving(state: usize) -> (bool, bool) {
    let (vehicle, speed, limit) = driving_state(state);
    (vehicle, vehicle && speed >= limit)
}

pub(super) fn frame() {
    if score::enabled() && let Some(&(motion, _)) = MOTION.get() {
        // Report actual vehicle state even in a forced camera flight.
        let (vehicle, active) = driving(motion);
        score::frame(vehicle, active, super::camera().map(|c| c.matrix[3]));
    }
}

extern "system" fn choose(wanted: u8, current: u8, object: usize) -> u32 {
    let Some(&(state, rule)) = MOTION.get() else { return u32::from(wanted) };
    let ramped = matches!(rule, Rule::Soft | Rule::Fine);
    if !rule.applies(wanted, current, || {
        let (vehicle, speed, limit) = driving_state(state);
        if !vehicle {
            return false;
        }
        if ramped { on_ramp(object, speed, limit) } else { speed >= limit }
    }) {
        return u32::from(wanted);
    }
    // SAFETY: callers pass a resolved object or null. The original's
    // unordered comparison takes the large arm for a NaN.
    let large = object != 0 && unsafe {
        let value = ((object + 0xc8) as *const f32).read_unaligned();
        value >= 7.0 || value.is_nan()
    };
    // SAFETY: the mapped motion state's direction flag.
    let side = large && unsafe { ((state + 0x20) as *const u8).read_volatile() != 0 };
    let (pressure, age) = if ramped {
        (larp_hle::cardmem::pressure_level(), score::oldest_us())
    } else {
        (0, 0)
    };
    let answer = rule.limit(wanted, current, large, side, pressure, age);
    score::held(wanted - answer);
    u32::from(answer)
}

pub(super) fn install(hash: &str, base: usize) {
    let score_on = std::env::var("LARP_STREAM_SCORE").as_deref() == Ok("1");
    let rule = Rule::parse(std::env::var("LARP_STREAM_SPEED_RULE").ok().as_deref());
    if !score_on && rule == Rule::Title { return; }
    let Some((f, m)) = larp_game::hooks::hooks(hash).and_then(|h| h.stream_speed.zip(h.mip_counts)) else {
        tracing::warn!("stream speed: unknown motion rule");
        return;
    };
    // SAFETY: build matched, before title startup. replace compares the
    // complete entry before writing. CL and DL are bands, R8 the object.
    // Return the band in EAX since one caller forwards the full register.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, choose as *const () as usize) } {
        Ok(()) => {
            let _ = MOTION.set((base + m.motion, rule));
            if score_on { score::enable(); }
            if matches!(rule, Rule::Soft | Rule::Fine) { score::observe_queue(); }
            tracing::info!(?rule, score_on, "stream speed: installed");
        }
        Err(e) => tracing::warn!("stream speed: motion rule unchanged: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_non_rising_bands_preserve_the_title() {
        for value in [None, Some("title"), Some("1"), Some("unknown")] {
            assert_eq!(Rule::parse(value), Rule::Title);
        }
        #[cfg(not(feature = "diagnostics"))]
        assert_eq!(Rule::parse(Some("force")), Rule::Title);
        #[cfg(feature = "diagnostics")]
        assert_eq!(Rule::parse(Some("force")), Rule::Force);
        for rule in [Rule::Title, Rule::Soft, Rule::Fine, Rule::Off] {
            assert!(!rule.applies(2, 3, || unreachable!()));
            assert!(!rule.applies(2, 2, || unreachable!()));
        }
        assert_eq!(Rule::parse(Some("fine")), Rule::Fine);
        #[cfg(feature = "diagnostics")]
        {
            assert!(!Rule::Force.applies(2, 3, || unreachable!()));
            assert!(!Rule::Force.applies(2, 2, || unreachable!()));
            assert!(Rule::Force.applies(3, 0, || unreachable!()));
        }
        assert!(!Rule::Off.applies(3, 0, || unreachable!()));
        assert!(!Rule::Soft.applies(3, 0, || false));
        assert!(!Rule::Fine.applies(3, 0, || false));
        assert!(Rule::Title.applies(3, 0, || true));
    }

    #[test]
    fn on_ramp_spreads_transition_deterministically_over_twenty_percent() {
        let limit = 28.0f32;
        assert!(!on_ramp(0, limit * 1.09, limit));
        assert!(on_ramp(0, limit * 1.10, limit));
        for i in 1usize..=64 {
            let ptr = i * 0x100;
            assert!(!on_ramp(ptr, limit - 0.01, limit));
            assert!(on_ramp(ptr, limit * 1.20, limit));
            assert_eq!(on_ramp(ptr, limit * 1.10, limit), on_ramp(ptr, limit * 1.10, limit));
        }
        // Distinct objects should not all flip at the exact same midpoint.
        let flips = (1usize..=64).filter(|&i| on_ramp(i * 0x100, limit * 1.10, limit)).count();
        assert!((8..=56).contains(&flips), "unexpected midpoint flips: {flips}");
    }

    #[test]
    fn soft_and_fine_only_relax_a_healthy_queue_and_never_exceed_demand() {
        for (large, side, title, soft) in [
            (false, false, 0, 2), (true, false, 2, 3), (true, true, 1, 3),
        ] {
            #[cfg(feature = "diagnostics")]
            assert_eq!(Rule::Force.limit(3, 0, large, side, 0, 0), title);
            assert_eq!(Rule::Title.limit(3, 0, large, side, 0, 0), title);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 0, 25_000), soft);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 0, 25_001), title);
            assert_eq!(Rule::Soft.limit(3, 0, large, side, 1, 0), title);
            assert_eq!(Rule::Soft.limit(1, 0, large, side, 0, 0), 1);
            assert_eq!(Rule::Fine.limit(3, 0, large, side, 0, 25_000), 3);
            assert_eq!(Rule::Fine.limit(3, 2, large, side, 0, 25_001), 2);
            assert_eq!(Rule::Fine.limit(3, 2, large, side, 1, 0), 2);
            assert_eq!(Rule::Fine.limit(1, 0, large, side, 0, 0), 1);
        }
    }

    #[test]
    fn soft_keeps_band_two_when_a_three_request_meets_backlog_or_pressure() {
        for (large, side) in [(false, false), (true, true), (true, false)] {
            assert_eq!(Rule::Soft.limit(3, 2, large, side, 0, 25_001), 2);
            assert_eq!(Rule::Soft.limit(3, 2, large, side, 1, 0), 2);
        }
        assert_eq!(Rule::Soft.limit(3, 2, true, true, 0, 0), 3);
        assert_eq!(Rule::Title.limit(3, 2, false, false, 0, 0), 0);
        #[cfg(feature = "diagnostics")]
        assert_eq!(Rule::Force.limit(3, 2, true, true, 0, 0), 1);
    }

    #[test]
    fn vehicle_flag_and_inclusive_speed_threshold_are_both_required() {
        let mut state = [0u32; 13];
        let sample = |v: &[u32; 13]| driving(v.as_ptr() as usize);
        state[12] = 28f32.to_bits();
        state[4] = 28f32.to_bits();
        assert_eq!(sample(&state), (false, false));
        state[7] = 1 << 8;
        assert_eq!(sample(&state), (true, true));
        state[4] = 27.9f32.to_bits();
        assert_eq!(sample(&state), (true, false));
        state[4] = f32::NAN.to_bits();
        assert_eq!(sample(&state), (true, false));
    }
}
