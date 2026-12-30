//! SM 6.6 native `half` (`f16`) lowering (`LARP_NATIVE_HALF`).
//!
//! Lowers scalar (`v_add_f16`, `v_sub_f16`, `v_subrev_f16`, `v_mul_f16`,
//! `v_min_f16`, `v_max_f16`, `v_min3_f16`, `v_max3_f16`, `v_med3_f16`,
//! `v_fma_f16`, `v_fmac_f16`, `v_mad_f16`, `v_mac_f16`, `v_cvt_f16_f32`,
//! `v_cvt_f32_f16`, unary math/rounding, `v_cvt_f16_u16`/`i16`), compares
//! (`v_cmp_*_f16` / `v_cmpx_*_f16`), and packed (`v_pk_add_f16`, `v_pk_mul_f16`,
//! `v_pk_min_f16`, `v_pk_max_f16`, `v_pk_fma_f16`) 16-bit float ops directly in
//! DXIL `half` (`f16`), setting `flags::NATIVE_16BIT_OPS | flags::LOW_PRECISION_PRESENT`
//! (SFI0 bit `0x4_0000`).
//!
//! Back-to-back chains stay in native `half` SSA registers via the `opt.rs`
//! `Trunc`/`And`/`Or`/`LShr`/`Shl` pack/unpack peepholes. `TypeDef::Half` ops
//! never receive LLVM `fast` (`0x1f`) flags, keeping 1:1 console precision.
//!
//! Default ON on NVIDIA hosts; `LARP_NATIVE_HALF=0`/`off` disables,
//! `LARP_NATIVE_HALF=1`/`on` forces on.

use std::sync::OnceLock;

use super::super::bitcode::{Attr, Bin, Cast, V, pred};
use super::super::shader::flags;
use super::{Lower, Why};
use crate::gfx10::{Fields, Operand};
use crate::ir::{Inst, Reg};

#[cfg(test)]
thread_local! {
    pub(super) static TEST_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn parse_override(v: Option<&str>) -> Option<bool> {
    let raw = v?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "0" | "off" | "false" | "no" => Some(false),
        "1" | "on" | "true" | "yes" => Some(true),
        _ => None,
    }
}

/// Whether SM 6.6 native `half` lowering is active (`LARP_NATIVE_HALF`).
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_OVERRIDE.get() {
        return v;
    }
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    let ov = *OVERRIDE
        .get_or_init(|| parse_override(std::env::var("LARP_NATIVE_HALF").ok().as_deref()));
    ov.unwrap_or_else(super::super::host_nvidia)
}

impl Lower<'_> {
    /// Converts the low 16 bits of an `i32` value to native DXIL `half`.
    pub(super) fn u32_to_half(&mut self, raw_i32: V) -> V {
        let c = self.cur;
        let i16t = self.s.m.int(16);
        let halft = self.s.m.half();
        let t = self.s.m.cast(c, Cast::Trunc, raw_i32, i16t);
        self.s.m.cast(c, Cast::Bitcast, t, halft)
    }

    /// Converts a native DXIL `half` to a zero-extended `i32` (low 16 bits).
    pub(super) fn half_to_u32(&mut self, h: V) -> V {
        let c = self.cur;
        let i16t = self.s.m.int(16);
        let i32t = self.s.t.i32;
        let b = self.s.m.cast(c, Cast::Bitcast, h, i16t);
        self.s.m.cast(c, Cast::ZExt, b, i32t)
    }

    /// Native `half` `fcmp` for `v_cmp_*_f16` / `v_cmpx_*_f16`.
    pub(super) fn cmp_f16_native(&mut self, inst: &Inst, op: &str) -> Result<V, Why> {
        if op == "f" {
            return Ok(self.s.m.bool(false));
        }
        if op == "tru" {
            return Ok(self.s.m.bool(true));
        }
        self.s.flags |= flags::NATIVE_16BIT_OPS | flags::LOW_PRECISION_PRESENT;
        let c = self.cur;
        let (a, b) = (self.half_hsrc(inst, 0)?, self.half_hsrc(inst, 1)?);
        if op == "lg" {
            // Ordered and not equal, false for a NaN, as `olt | ogt`.
            let lt = self.s.m.cmp(c, pred::OLT, a, b);
            let gt = self.s.m.cmp(c, pred::OGT, a, b);
            return Ok(self.s.m.bin(c, Bin::Or, lt, gt));
        }
        let p = match op {
            "lt" => pred::OLT,
            "eq" => pred::OEQ,
            "le" => pred::OLE,
            "gt" => pred::OGT,
            "ge" => pred::OGE,
            "o" => pred::ORD,
            "u" => pred::UNO,
            "nge" => pred::ULT,
            "nlg" => pred::UEQ,
            "ngt" => pred::ULE,
            "nle" => pred::UGT,
            "neq" => pred::UNE,
            "nlt" => pred::UGE,
            _ => return Err(inst.name()),
        };
        Ok(self.s.m.cmp(c, p, a, b))
    }

    /// Bit-level NaN test on native `half` (`(bits & 0x7FFF) > 0x7C00`), immune to
    /// driver fast-math NaN elision.
    fn is_nan_f16(&mut self, h: V) -> V {
        let c = self.cur;
        let i16t = self.s.m.int(16);
        let bits = self.s.m.cast(c, Cast::Bitcast, h, i16t);
        let mask = self.s.m.int_const(i16t, 0x7FFF);
        let abs = self.s.m.bin(c, Bin::And, bits, mask);
        let inf = self.s.m.int_const(i16t, 0x7C00);
        self.s.m.cmp(c, pred::IUGT, abs, inf)
    }

    /// Native `half` median of three with RDNA2 NaN-to-minimum and `-0.0 < +0.0` semantics.
    fn med3_f16(&mut self, a: V, b: V, third: V) -> V {
        let c = self.cur;
        let lo = self.max_min_f16(false, a, b);
        let hi = self.max_min_f16(true, a, b);
        let t = self.max_min_f16(false, hi, third);
        let median = self.max_min_f16(true, lo, t);
        if super::host_float_bits() & 4 != 0 {
            return median;
        }
        let least = self.max_min_f16(false, lo, third);
        let nan_a = self.is_nan_f16(a);
        let nan_b = self.is_nan_f16(b);
        let nan_3 = self.is_nan_f16(third);
        let nan_ab = self.s.m.bin(c, Bin::Or, nan_a, nan_b);
        let nan = self.s.m.bin(c, Bin::Or, nan_ab, nan_3);
        self.s.m.select(c, nan, least, median)
    }

    /// An f16 source as native `half`, with its abs/neg modifiers applied.
    fn half_hsrc(&mut self, inst: &Inst, k: usize) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        let raw = self.half_src(inst, k)?;
        let c = self.cur;
        let halft = self.s.m.half();
        let mut h = self.u32_to_half(raw);
        if v.abs >> k & 1 != 0 {
            h = self.s.op(c, "unary.f16", Attr::ReadNone, halft, 6, &[h]);
        }
        if v.neg >> k & 1 != 0 {
            let nz = self.s.m.f16(0x8000);
            h = self.s.m.bin(c, Bin::Sub, nz, h);
        }
        Ok(h)
    }

    /// Native `half` FMax (op 35) / FMin (op 36) with exact RDNA2 `-0.0 < +0.0`
    /// tiebreaker when `host_float_bits() & 1 == 0`.
    fn max_min_f16(&mut self, max: bool, a: V, b: V) -> V {
        let c = self.cur;
        let halft = self.s.m.half();
        let r = self.s.op(
            c,
            "binary.f16",
            Attr::ReadNone,
            halft,
            if max { 35 } else { 36 },
            &[a, b],
        );
        if super::host_float_bits() & 1 != 0 {
            return r;
        }
        let i16t = self.s.m.int(16);
        let ia = self.s.m.cast(c, Cast::Bitcast, a, i16t);
        let ib = self.s.m.cast(c, Cast::Bitcast, b, i16t);
        let either = self.s.m.bin(c, Bin::Or, ia, ib);
        let magnitude = self.s.m.int_const(i16t, 0x7FFF);
        let either = self.s.m.bin(c, Bin::And, either, magnitude);
        let zero = self.s.m.int_const(i16t, 0);
        let zeros = self.s.m.cmp(c, pred::EQ, either, zero);
        // Of two zeros, +0 unless both are -0 (max), -0 unless neither (min).
        let op = if max { Bin::And } else { Bin::Or };
        let sign = self.s.m.bin(c, op, ia, ib);
        let signed = self.s.m.cast(c, Cast::Bitcast, sign, halft);
        self.s.m.select(c, zeros, signed, r)
    }

    /// Lowers `v_cvt_f16_f32` (`Cast::FpTrunc`) and `v_cvt_f32_f16` (`Cast::FpExt`)
    /// natively in SM 6.6 `half` when `on()` and `mode16 != Some(3)` (RTZ).
    pub(super) fn try_cvt_f16_native(
        &mut self,
        inst: &Inst,
        name: &str,
        guard: Option<V>,
    ) -> Option<Result<(), Why>> {
        if !on() || self.mode16 == Some(3) {
            return None;
        }
        match name {
            "v_cvt_f16_f32" => Some(self.cvt_f16_f32_native(inst, guard)),
            "v_cvt_f32_f16" => Some(self.cvt_f32_f16_native(inst, guard)),
            _ => None,
        }
    }

    fn cvt_f16_f32_native(&mut self, inst: &Inst, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        self.s.flags |= flags::NATIVE_16BIT_OPS | flags::LOW_PRECISION_PRESENT;
        let mut f = self.fsrc(inst, 0)?;
        if v.omod != 0 {
            let factor = [1.0f32, 2.0, 4.0, 0.5][usize::from(v.omod)];
            let k = self.s.m.f32(factor.to_bits());
            f = self.s.m.bin(self.cur, Bin::Mul, f, k);
        }
        if v.clamp {
            f = self.unary(7, f);
        }
        let halft = self.s.m.half();
        let h = self.s.m.cast(self.cur, Cast::FpTrunc, f, halft);
        let u = self.half_to_u32(h);
        self.write_half(inst, u, guard)
    }

    fn cvt_f32_f16_native(&mut self, inst: &Inst, guard: Option<V>) -> Result<(), Why> {
        self.s.flags |= flags::NATIVE_16BIT_OPS | flags::LOW_PRECISION_PRESENT;
        let h = self.half_hsrc(inst, 0)?;
        let f = self.s.m.cast(self.cur, Cast::FpExt, h, self.s.t.f32);
        self.write_f(inst, f, guard)
    }

    /// Hook called from `valu16_op`: lowers supported scalar f16 ops natively
    /// when `on()`, `mode16 != Some(3)`, and `v.omod == 0`
    /// (with `v_cvt_f16_f32` / `v_cvt_f32_f16` also handling `v.omod` in `f32`).
    pub(super) fn try_valu16_native(
        &mut self,
        inst: &Inst,
        name: &str,
        guard: Option<V>,
    ) -> Option<Result<(), Why>> {
        if !on() || self.mode16 == Some(3) {
            return None;
        }
        if let Some(r) = self.try_cvt_f16_native(inst, name, guard) {
            return Some(r);
        }
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        if v.omod != 0 {
            return None;
        }
        if matches!(
            name,
            "v_rcp_f16"
                | "v_sqrt_f16"
                | "v_rsq_f16"
                | "v_log_f16"
                | "v_exp_f16"
                | "v_fract_f16"
                | "v_trunc_f16"
                | "v_floor_f16"
                | "v_ceil_f16"
                | "v_rndne_f16"
                | "v_sin_f16"
                | "v_cos_f16"
                | "v_cvt_f16_u16"
                | "v_cvt_f16_i16"
        ) {
            return Some(self.valu16_unary_native(inst, name, guard));
        }
        if !matches!(
            name,
            "v_add_f16"
                | "v_sub_f16"
                | "v_subrev_f16"
                | "v_mul_f16"
                | "v_min_f16"
                | "v_max_f16"
                | "v_fma_f16"
                | "v_fmac_f16"
                | "v_mad_f16"
                | "v_mac_f16"
                | "v_min3_f16"
                | "v_max3_f16"
                | "v_med3_f16"
        ) {
            return None;
        }
        Some(self.valu16_native(inst, name, guard))
    }

    fn valu16_unary_native(
        &mut self,
        inst: &Inst,
        name: &str,
        guard: Option<V>,
    ) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        self.s.flags |= flags::NATIVE_16BIT_OPS | flags::LOW_PRECISION_PRESENT;
        let c = self.cur;
        let halft = self.s.m.half();
        let mut r = match name {
            "v_cvt_f16_u16" | "v_cvt_f16_i16" => {
                let raw = self.half_src(inst, 0)?;
                let i16t = self.s.m.int(16);
                let x = self.s.m.cast(c, Cast::Trunc, raw, i16t);
                let op = if name == "v_cvt_f16_i16" {
                    Cast::SiToFp
                } else {
                    Cast::UiToFp
                };
                self.s.m.cast(c, op, x, halft)
            }
            "v_rcp_f16" => {
                let a = self.half_hsrc(inst, 0)?;
                let one = self.s.m.f16(0x3C00);
                self.s.m.bin(c, Bin::SDiv, one, a)
            }
            "v_sin_f16" | "v_cos_f16" => {
                // Keep turn-to-radian 2*pi scaling in f32 (exact) with native half FpExt/FpTrunc.
                let a = self.half_hsrc(inst, 0)?;
                let f = self.s.m.cast(c, Cast::FpExt, a, self.s.t.f32);
                let t = self.trig_turns(f, name == "v_cos_f16");
                self.s.m.cast(c, Cast::FpTrunc, t, halft)
            }
            "v_fract_f16" => {
                let a = self.half_hsrc(inst, 0)?;
                let r = self.s.op(c, "unary.f16", Attr::ReadNone, halft, 22, &[a]);
                // Any f16 in (-2^-11, 0) has fract >= 1.0h; clamp to 0x3BFF (1 - 2^-11).
                let one = self.s.m.f16(0x3C00);
                let below_one = self.s.m.f16(0x3BFF);
                let over = self.s.m.cmp(c, pred::OGE, r, one);
                self.s.m.select(c, over, below_one, r)
            }
            _ => {
                let a = self.half_hsrc(inst, 0)?;
                let op = match name {
                    "v_sqrt_f16" => 24,
                    "v_rsq_f16" => 25,
                    "v_log_f16" => 23,
                    "v_exp_f16" => 21,
                    "v_trunc_f16" => 29,
                    "v_floor_f16" => 27,
                    "v_ceil_f16" => 28,
                    "v_rndne_f16" => 26,
                    _ => unreachable!(),
                };
                self.s.op(c, "unary.f16", Attr::ReadNone, halft, op, &[a])
            }
        };
        if v.clamp {
            r = self.s.op(c, "unary.f16", Attr::ReadNone, halft, 7, &[r]);
        }
        let u = self.half_to_u32(r);
        self.write_half(inst, u, guard)
    }

    fn valu16_native(&mut self, inst: &Inst, name: &str, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        self.s.flags |= flags::NATIVE_16BIT_OPS | flags::LOW_PRECISION_PRESENT;
        let c = self.cur;
        let halft = self.s.m.half();
        let a = self.half_hsrc(inst, 0)?;
        let b = self.half_hsrc(inst, 1)?;
        let mut r = match name {
            "v_add_f16" => self.s.m.bin(c, Bin::Add, a, b),
            "v_sub_f16" => self.s.m.bin(c, Bin::Sub, a, b),
            "v_subrev_f16" => self.s.m.bin(c, Bin::Sub, b, a),
            "v_mul_f16" => self.s.m.bin(c, Bin::Mul, a, b),
            "v_min_f16" => self.max_min_f16(false, a, b),
            "v_max_f16" => self.max_min_f16(true, a, b),
            "v_min3_f16" => {
                let third = self.half_hsrc(inst, 2)?;
                let t = self.max_min_f16(false, a, b);
                self.max_min_f16(false, t, third)
            }
            "v_max3_f16" => {
                let third = self.half_hsrc(inst, 2)?;
                let t = self.max_min_f16(true, a, b);
                self.max_min_f16(true, t, third)
            }
            "v_med3_f16" => {
                let third = self.half_hsrc(inst, 2)?;
                self.med3_f16(a, b, third)
            }
            "v_fma_f16" | "v_fmac_f16" | "v_mad_f16" | "v_mac_f16" => {
                let acc = if matches!(name, "v_fmac_f16" | "v_mac_f16") {
                    let Some(Operand::Vector { reg, .. }) = v.dst else {
                        return Err("an accumulator");
                    };
                    let x = self.i32_of(inst.read(Reg::V(reg)).ok_or("an accumulator")?)?;
                    let x = if v.opsel >> 3 & 1 != 0 {
                        let k16 = self.s.m.i32(16);
                        self.s.m.bin(c, Bin::LShr, x, k16)
                    } else {
                        x
                    };
                    let m = self.s.m.i32(0xFFFF);
                    let x = self.s.m.bin(c, Bin::And, x, m);
                    self.u32_to_half(x)
                } else {
                    self.half_hsrc(inst, 2)?
                };
                self.s
                    .op(c, "tertiary.f16", Attr::ReadNone, halft, 46, &[a, b, acc])
            }
            _ => unreachable!(),
        };
        if v.clamp {
            r = self.s.op(c, "unary.f16", Attr::ReadNone, halft, 7, &[r]);
        }
        let u = self.half_to_u32(r);
        self.write_half(inst, u, guard)
    }

    /// Hook called from `lower.rs` for `v_fma_mix_f32`, `v_fma_mixlo_f16`, and `v_fma_mixhi_f16`.
    /// Bridges `f16` sources via `Cast::FpExt` and `f16` results via `Cast::FpTrunc`
    /// so back-to-back native `half` chains avoid `legacyF16ToF32` / `legacyF32ToF16`.
    pub(super) fn try_fma_mix_native(
        &mut self,
        inst: &Inst,
        name: &str,
        guard: Option<V>,
    ) -> Option<Result<(), Why>> {
        if !on() || self.mode16 == Some(3) {
            return None;
        }
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        if name == "v_fma_mix_f32" && (v.opsel_hi & 0x7) == 0 {
            return None;
        }
        Some(self.fma_mix_native(inst, name, guard))
    }

    fn fma_mix_native(&mut self, inst: &Inst, name: &str, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        self.s.flags |= flags::NATIVE_16BIT_OPS | flags::LOW_PRECISION_PRESENT;
        let c = self.cur;
        let halft = self.s.m.half();
        let f32t = self.s.t.f32;
        let mut xs = [V::Const(0); 3];
        for (i, slot) in xs.iter_mut().enumerate() {
            let op = v.src.get(i).ok_or("a missing operand")?;
            let mut x = if v.opsel_hi >> i & 1 != 0 {
                let raw = self.f16_operand(inst, op)?;
                let raw = if v.opsel >> i & 1 != 0 {
                    let k16 = self.s.m.i32(16);
                    self.s.m.bin(c, Bin::LShr, raw, k16)
                } else {
                    raw
                };
                let h = self.u32_to_half(raw);
                self.s.m.cast(c, Cast::FpExt, h, f32t)
            } else {
                let raw = self.operand(inst, op)?;
                self.as_float(raw)
            };
            // In v_fma_mix*, neg_hi carries abs and neg carries negation.
            if v.neg_hi >> i & 1 != 0 {
                x = self.unary(6, x);
            }
            if v.neg >> i & 1 != 0 {
                let z = self.s.m.f32(0x8000_0000);
                x = self.s.m.bin(c, Bin::Sub, z, x);
            }
            *slot = x;
        }
        let mut r = self.fmad(xs[0], xs[1], xs[2]);
        if name == "v_fma_mix_f32" {
            return self.write_f(inst, r, guard);
        }
        if v.clamp {
            r = self.unary(7, r);
        }
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return Err("a mixed-precision result");
        };
        let old = match inst.read(Reg::V(reg)).map(|o| self.i32_of(o)) {
            Some(Ok(o)) => o,
            _ => self.s.m.i32(0),
        };
        let h_val = self.s.m.cast(c, Cast::FpTrunc, r, halft);
        let h = self.half_to_u32(h_val);
        let (keep, h) = if name == "v_fma_mixhi_f16" {
            let k16 = self.s.m.i32(16);
            (0xFFFF, self.s.m.bin(c, Bin::Shl, h, k16))
        } else {
            (0xFFFF_0000, h)
        };
        let keep = self.s.m.i32(keep);
        let old = self.s.m.bin(c, Bin::And, old, keep);
        let x = self.s.m.bin(c, Bin::Or, old, h);
        self.write(inst, Reg::V(reg), x, guard);
        Ok(())
    }

    /// Hook called from `packed16`: lowers supported packed f16 ops natively
    /// when `on()` and `mode16 != Some(3)`.
    pub(super) fn try_packed16_native(
        &mut self,
        inst: &Inst,
        op: &str,
        guard: Option<V>,
    ) -> Option<Result<(), Why>> {
        if !on() || self.mode16 == Some(3) {
            return None;
        }
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        if v.omod != 0 {
            return None;
        }
        if !matches!(op, "add_f16" | "mul_f16" | "min_f16" | "max_f16" | "fma_f16") {
            return None;
        }
        Some(self.packed16_native(inst, op, guard))
    }

    fn packed16_native(&mut self, inst: &Inst, op: &str, guard: Option<V>) -> Result<(), Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        self.s.flags |= flags::NATIVE_16BIT_OPS | flags::LOW_PRECISION_PRESENT;
        let n = if op == "fma_f16" { 3 } else { 2 };
        let c = self.cur;
        let halft = self.s.m.half();
        let mut halves = [V::Const(0); 2];
        for (lane, high) in [false, true].into_iter().enumerate() {
            let mut xs = [V::Const(0); 3];
            for k in 0..n {
                let raw = self.packed_src(inst, k, high, true)?;
                let mut h = self.u32_to_half(raw);
                if v.abs >> k & 1 != 0 {
                    h = self.s.op(c, "unary.f16", Attr::ReadNone, halft, 6, &[h]);
                }
                let neg = if high { v.neg_hi } else { v.neg };
                if neg >> k & 1 != 0 {
                    let nz = self.s.m.f16(0x8000);
                    h = self.s.m.bin(c, Bin::Sub, nz, h);
                }
                xs[k] = h;
            }
            let mut r = match op {
                "add_f16" => self.s.m.bin(c, Bin::Add, xs[0], xs[1]),
                "mul_f16" => self.s.m.bin(c, Bin::Mul, xs[0], xs[1]),
                "min_f16" => self.max_min_f16(false, xs[0], xs[1]),
                "max_f16" => self.max_min_f16(true, xs[0], xs[1]),
                "fma_f16" => self.s.op(
                    c,
                    "tertiary.f16",
                    Attr::ReadNone,
                    halft,
                    46,
                    &[xs[0], xs[1], xs[2]],
                ),
                _ => unreachable!(),
            };
            if v.clamp {
                r = self.s.op(c, "unary.f16", Attr::ReadNone, halft, 7, &[r]);
            }
            halves[lane] = self.half_to_u32(r);
        }
        let k16 = self.s.m.i32(16);
        let hi = self.s.m.bin(c, Bin::Shl, halves[1], k16);
        let r = self.s.m.bin(c, Bin::Or, halves[0], hi);
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return Err("a packed result outside a VGPR");
        };
        self.write(inst, Reg::V(reg), r, guard);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{TEST_OVERRIDE, parse_override};
    use crate::dxbc::{Container, FourCC};
    use crate::emit::bitcode::{Bin, Cast, Module, Term, opt};
    use crate::emit::emit;
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo,
        UsedResource,
    };
    use crate::{io, ir, resource, structure};

    struct NativeHalfGuard(Option<bool>);
    impl NativeHalfGuard {
        fn set(on: bool) -> Self {
            Self(TEST_OVERRIDE.replace(Some(on)))
        }
    }
    impl Drop for NativeHalfGuard {
        fn drop(&mut self) {
            TEST_OVERRIDE.set(self.0);
        }
    }

    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25,
        ]
    }

    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    #[allow(clippy::too_many_arguments)]
    const fn vop3_mod(
        op: u16,
        vdst: u8,
        src0: u16,
        src1: u16,
        src2: u16,
        abs: u8,
        neg: u8,
        clamp: bool,
    ) -> [u32; 2] {
        vop3_full(op, vdst, src0, src1, src2, 0, abs, neg, 0, clamp)
    }

    #[allow(clippy::too_many_arguments)]
    const fn vop3_full(
        op: u16,
        vdst: u8,
        src0: u16,
        src1: u16,
        src2: u16,
        opsel: u8,
        abs: u8,
        neg: u8,
        omod: u8,
        clamp: bool,
    ) -> [u32; 2] {
        [
            0x35 << 26
                | (op as u32 & 0x3FF) << 16
                | (clamp as u32) << 15
                | (opsel as u32 & 0xF) << 11
                | (abs as u32 & 7) << 8
                | vdst as u32,
            (neg as u32 & 7) << 29
                | (omod as u32 & 3) << 27
                | (src0 as u32 & 0x1FF)
                | (src1 as u32 & 0x1FF) << 9
                | (src2 as u32 & 0x1FF) << 18,
        ]
    }

    #[allow(clippy::too_many_arguments)]
    const fn vop3p(
        op: u16,
        vdst: u8,
        src0: u16,
        src1: u16,
        src2: u16,
        opsel: u8,
        opsel_hi: u8,
        neg: u8,
        neg_hi: u8,
        clamp: bool,
    ) -> [u32; 2] {
        [
            0x33 << 26
                | (op as u32 & 0x7F) << 16
                | (clamp as u32) << 15
                | (((opsel_hi as u32 >> 2) & 1) << 14)
                | ((opsel as u32 & 7) << 11)
                | ((neg_hi as u32 & 7) << 8)
                | vdst as u32,
            ((neg as u32 & 7) << 29)
                | ((opsel_hi as u32 & 3) << 27)
                | ((src2 as u32 & 0x1FF) << 18)
                | ((src1 as u32 & 0x1FF) << 9)
                | (src0 as u32 & 0x1FF),
        ]
    }

    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    const fn sgpr(n: u8) -> u16 {
        n as u16
    }

    const fn vgpr(n: u8) -> u16 {
        256 + n as u16
    }

    fn emit_cs(body: &[u32]) -> Vec<u8> {
        let mut words = Vec::new();
        words.push(vop1(0x01, 0, sgpr(0))); // v_mov_b32 v0, s0
        words.push(vop1(0x01, 1, sgpr(1))); // v_mov_b32 v1, s1
        words.push(vop1(0x01, 2, sgpr(2))); // v_mov_b32 v2, s2
        words.extend_from_slice(body);
        words.push(s_mov_b32(6, 4));
        words.push(s_mov_b32(7, 0x80)); // 0
        words.extend_from_slice(&s_load_dwordx4(8, 6));
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
                threads: [1, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let container_bytes = crate::emit::container::build(&[]);
        let c = Container::parse(&container_bytes).unwrap();
        let p = ir::build(&native.patched_code(), native.wave64, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        emit(&c, &native, &p, &st, &io, &res)
            .expect("emit cs")
            .dxil
    }

    fn sfi0_flags(dxil: &[u8]) -> u64 {
        let c = Container::parse(dxil).expect("parse dxil");
        let sfi0 = c.part(FourCC::SFI0).expect("SFI0 part");
        u64::from_le_bytes(sfi0.data[..8].try_into().unwrap())
    }

    fn validate_dxil(dxil: &[u8]) {
        #[cfg(windows)]
        {
            if let Ok(mut v) = crate::emit::validator::Validator::load(
                crate::emit::validator::Validator::default_path().as_deref(),
            ) {
                v.validate(&mut dxil.to_vec())
                    .unwrap_or_else(|e| panic!("SM 6.6 DXIL validation failed: {e}"));
            }
        }
        #[cfg(not(windows))]
        let _ = dxil;
    }

    #[test]
    fn env_override_parses_known_values() {
        assert_eq!(parse_override(None), None);
        assert_eq!(parse_override(Some("")), None);
        assert_eq!(parse_override(Some("maybe")), None);
        assert_eq!(parse_override(Some("0")), Some(false));
        assert_eq!(parse_override(Some("off")), Some(false));
        assert_eq!(parse_override(Some("FALSE")), Some(false));
        assert_eq!(parse_override(Some("no")), Some(false));
        assert_eq!(parse_override(Some("1")), Some(true));
        assert_eq!(parse_override(Some("on")), Some(true));
        assert_eq!(parse_override(Some("TRUE")), Some(true));
        assert_eq!(parse_override(Some("yes")), Some(true));
    }

    #[test]
    fn native_f16_scalar_ops_validate() {
        let mut body = Vec::new();
        body.extend_from_slice(&vop3_mod(0x132, 3, vgpr(0), vgpr(1), 0, 0, 0, false)); // v_add_f16
        body.extend_from_slice(&vop3_mod(0x135, 4, vgpr(3), vgpr(2), 0, 1, 2, false)); // v_mul_f16 |v3|, -v2
        body.extend_from_slice(&vop3_mod(0x34b, 0, vgpr(4), vgpr(1), vgpr(2), 0, 0, true)); // v_fma_f16 clamp

        let dxil_off = {
            let _g = NativeHalfGuard::set(false);
            emit_cs(&body)
        };
        assert_eq!(sfi0_flags(&dxil_off) & 0x4_0000, 0);
        validate_dxil(&dxil_off);

        let dxil_on = {
            let _g = NativeHalfGuard::set(true);
            emit_cs(&body)
        };
        assert_ne!(
            sfi0_flags(&dxil_on) & 0x4_0000,
            0,
            "LARP_NATIVE_HALF=1 must set SFI0 Native16BitOps (0x4_0000)"
        );
        validate_dxil(&dxil_on);
    }

    #[test]
    fn native_f16_packed_ops_validate() {
        let mut body = Vec::new();
        body.extend_from_slice(&vop3p(0x00f, 3, vgpr(0), vgpr(1), 0, 0b01, 0b10, 0b01, 0b10, false)); // v_pk_add_f16
        body.extend_from_slice(&vop3p(0x010, 4, vgpr(3), vgpr(2), 0, 0b00, 0b11, 0b00, 0b01, false)); // v_pk_mul_f16
        body.extend_from_slice(&vop3p(0x011, 5, vgpr(4), vgpr(1), 0, 0b00, 0b11, 0b00, 0b00, false)); // v_pk_min_f16
        body.extend_from_slice(&vop3p(0x012, 6, vgpr(5), vgpr(2), 0, 0b00, 0b11, 0b00, 0b00, false)); // v_pk_max_f16
        body.extend_from_slice(&vop3p(0x00e, 0, vgpr(6), vgpr(1), vgpr(2), 0b000, 0b111, 0b000, 0b000, true)); // v_pk_fma_f16 clamp

        let dxil_off = {
            let _g = NativeHalfGuard::set(false);
            emit_cs(&body)
        };
        assert_eq!(sfi0_flags(&dxil_off) & 0x4_0000, 0);
        validate_dxil(&dxil_off);

        let dxil_on = {
            let _g = NativeHalfGuard::set(true);
            emit_cs(&body)
        };
        assert_ne!(sfi0_flags(&dxil_on) & 0x4_0000, 0);
        validate_dxil(&dxil_on);
    }

    #[test]
    fn native_f16_cmp_minmax_unary_cvt_validate() {
        let mut body = Vec::new();
        // v_cvt_f16_f32 v3, v0
        body.push(vop1(0x00a, 3, vgpr(0)));
        // v_min_f16 v4, v3, v1
        body.extend_from_slice(&vop3_mod(0x13a, 4, vgpr(3), vgpr(1), 0, 0, 0, false));
        // v_max_f16 v5, v4, v2
        body.extend_from_slice(&vop3_mod(0x139, 5, vgpr(4), vgpr(2), 0, 0, 0, false));
        // v_med3_f16 v6, v3, v4, v5 (VOP3 0x357)
        body.extend_from_slice(&vop3_mod(0x357, 6, vgpr(3), vgpr(4), vgpr(5), 0, 0, false));
        // v_rcp_f16 v3, v6 (VOP1 0x054)
        body.push(vop1(0x054, 3, vgpr(6)));
        // v_sqrt_f16 v4, v3 (VOP1 0x055)
        body.push(vop1(0x055, 4, vgpr(3)));
        // v_fract_f16 v5, v4 (VOP1 0x05f)
        body.push(vop1(0x05f, 5, vgpr(4)));
        // v_cmp_lt_f16 vcc_lo, v5, v1 (VOP3 0x0c9)
        body.extend_from_slice(&vop3_mod(0x0c9, 106, vgpr(5), vgpr(1), 0, 0, 0, false));
        // v_cvt_f32_f16 v0, v5 (VOP1 0x00b)
        body.push(vop1(0x00b, 0, vgpr(5)));

        let dxil_on = {
            let _g = NativeHalfGuard::set(true);
            emit_cs(&body)
        };
        assert_ne!(sfi0_flags(&dxil_on) & 0x4_0000, 0);
        validate_dxil(&dxil_on);
    }

    #[test]
    fn native_f16_fma_mix_validate() {
        let mut body = Vec::new();
        // v_fma_mix_f32 v3, v0, v1, v2 (opsel_hi=0b011: src0/src1 f16, src2 f32)
        body.extend_from_slice(&vop3p(
            0x020,
            3,
            vgpr(0),
            vgpr(1),
            vgpr(2),
            0b000,
            0b011,
            0b000,
            0b000,
            false,
        ));
        // v_fma_mixlo_f16 v4, v3, v1, v2 (opsel_hi=0b110: src0 f32, src1/src2 f16)
        body.extend_from_slice(&vop3p(
            0x021,
            4,
            vgpr(3),
            vgpr(1),
            vgpr(2),
            0b010,
            0b110,
            0b001,
            0b000,
            false,
        ));
        // v_fma_mixhi_f16 v0, v4, v1, v2 clamp (opsel_hi=0b111: all f16)
        body.extend_from_slice(&vop3p(
            0x022,
            0,
            vgpr(4),
            vgpr(1),
            vgpr(2),
            0b000,
            0b111,
            0b000,
            0b010,
            true,
        ));

        let dxil_off = {
            let _g = NativeHalfGuard::set(false);
            emit_cs(&body)
        };
        assert_eq!(sfi0_flags(&dxil_off) & 0x4_0000, 0);
        validate_dxil(&dxil_off);

        let dxil_on = {
            let _g = NativeHalfGuard::set(true);
            emit_cs(&body)
        };
        assert_ne!(
            sfi0_flags(&dxil_on) & 0x4_0000,
            0,
            "v_fma_mix* with f16 operands/results under LARP_NATIVE_HALF=1 must set SFI0 0x4_0000"
        );
        validate_dxil(&dxil_on);
    }

    #[test]
    fn pack_unpack_peephole_collapses_scalar_and_packed_half_chains() {
        let mut m = Module::default();
        let void = m.void();
        let i16t = m.int(16);
        let i32t = m.int(32);
        let halft = m.half();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let entry = m.new_block();

        let h0 = m.f16(0x3C00); // 1.0h
        let h1 = m.f16(0x4000); // 2.0h
        let old = m.i32(0x1234_5678);
        let k_hi_mask = m.i32(0xFFFF_0000);
        let k_lo_mask = m.i32(0xFFFF);
        let k16 = m.i32(16);

        // Scalar chain: Trunc(And(Or(And(old, 0xFFFF_0000), ZExt(Bitcast(h0 -> i16))), 0xFFFF) -> i16) -> Bitcast -> half
        let b0 = m.cast(entry, Cast::Bitcast, h0, i16t);
        let z0 = m.cast(entry, Cast::ZExt, b0, i32t);
        let old_hi = m.bin(entry, Bin::And, old, k_hi_mask);
        let merged = m.bin(entry, Bin::Or, old_hi, z0);
        let masked = m.bin(entry, Bin::And, merged, k_lo_mask);
        let trunc0 = m.cast(entry, Cast::Trunc, masked, i16t);
        let h0_back = m.cast(entry, Cast::Bitcast, trunc0, halft);

        // Packed chain: Trunc(LShr(Or(ZExt(lo), Shl(ZExt(Bitcast(h1 -> i16)), 16)), 16) -> i16) -> Bitcast -> half
        let b1 = m.cast(entry, Cast::Bitcast, h1, i16t);
        let z1 = m.cast(entry, Cast::ZExt, b1, i32t);
        let hi_shifted = m.bin(entry, Bin::Shl, z1, k16);
        let lo_z = m.cast(entry, Cast::ZExt, b0, i32t);
        let packed = m.bin(entry, Bin::Or, lo_z, hi_shifted);
        let unshifted = m.bin(entry, Bin::LShr, packed, k16);
        let trunc1 = m.cast(entry, Cast::Trunc, unshifted, i16t);
        let h1_back = m.cast(entry, Cast::Bitcast, trunc1, halft);

        // Consume both results via a store so DEAD keeps the computation, and assert
        // every pack/unpack instruction collapsed completely out of the body.
        let sum = m.bin(entry, Bin::Add, h0_back, h1_back);
        let out_ptr = m.global("out_h", halft, 3);
        m.store(entry, out_ptr, sum);
        m.terminate(entry, Term::Ret);

        m.optimise(opt::FOLD | opt::DEAD);
        let usage = m.usage();
        assert!(usage.low_precision);
        assert_eq!(
            m.block_body_len(entry),
            2,
            "expected only fadd(h0, h1) and store after pack/unpack peephole"
        );
        let bytes = m.write();
        assert!(bytes.starts_with(b"BC\xC0\xDE"));
    }
}
