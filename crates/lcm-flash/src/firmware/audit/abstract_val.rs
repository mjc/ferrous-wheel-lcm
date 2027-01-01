use super::*;

/// Bit-level summary of a read-modify-write (RMW) value loaded from a
/// peripheral register and updated with bitwise `AND`/`BIC`/`ORR`.
///
/// Embedded code commonly edits a single pin by loading a 32-bit control
/// register, clearing/setting just that pin's bits, and writing it back.
/// Tracking `modified_bits` lets the verifier allow safe edits to unrelated
/// pins while rejecting edits that touch protected SWD or option-byte bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ModifiedRegister {
    /// Register address the value was originally loaded from.
    pub(super) source_addr: u32,
    /// Bits explicitly changed by `AND`/`BIC`/`ORR` (or helper mask args).
    pub(super) modified_bits: u32,
    /// Bits guaranteed to be `1` when written back (for example after `ORR`).
    pub(super) forced_ones: u32,
}

/// Abstract value tracked for one CPU register within a single basic block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum KnownValue {
    /// Runtime-dependent value (or unknown after a branch / call / stack load).
    #[default]
    Unknown,
    /// Exact 32-bit constant known at this point in the block.
    Constant(u32),
    /// Value loaded from an MMIO register and adjusted with bitwise ops.
    ModifiedRegister(ModifiedRegister),
}

impl KnownValue {
    pub(super) const fn from_load(source_addr: u32) -> Self {
        Self::ModifiedRegister(ModifiedRegister {
            source_addr,
            modified_bits: 0,
            forced_ones: 0,
        })
    }

    pub(super) const fn as_const(self) -> Option<u32> {
        match self {
            Self::Constant(v) => Some(v),
            Self::ModifiedRegister(_) | Self::Unknown => None,
        }
    }

    pub(super) const fn and_mask(self, mask: u32) -> Self {
        match self {
            Self::Constant(v) => Self::Constant(v & mask),
            Self::ModifiedRegister(rmw) => Self::ModifiedRegister(ModifiedRegister {
                source_addr: rmw.source_addr,
                modified_bits: rmw.modified_bits | !mask,
                forced_ones: rmw.forced_ones & mask,
            }),
            Self::Unknown => Self::Unknown,
        }
    }

    pub(super) const fn or_mask(self, bits: u32) -> Self {
        match self {
            Self::Constant(v) => Self::Constant(v | bits),
            Self::ModifiedRegister(rmw) => Self::ModifiedRegister(ModifiedRegister {
                source_addr: rmw.source_addr,
                modified_bits: rmw.modified_bits | bits,
                forced_ones: rmw.forced_ones | bits,
            }),
            Self::Unknown => Self::Unknown,
        }
    }
}

/// Current abstract values of all 16 Cortex-M0 registers (`r0..=r15`).
pub(super) struct RegFile([KnownValue; 16]);

impl RegFile {
    pub(super) fn new() -> Self {
        Self([KnownValue::Unknown; 16])
    }

    pub(super) fn get(&self, reg: Reg) -> KnownValue {
        self.0[reg.index()]
    }

    pub(super) fn set(&mut self, reg: Reg, value: KnownValue) {
        self.0[reg.index()] = value;
    }

    pub(super) fn clear_all(&mut self) {
        self.0.fill(KnownValue::Unknown);
    }

    /// Clear `r0..=r3` (arguments / return values clobbered by calls).
    pub(super) fn clear_arg_regs(&mut self) {
        self.0[..4].fill(KnownValue::Unknown);
    }

    /// Clear every register except the subset of `r4..=r7` encoded in
    /// `preserved_mask` (bits `4..=7`).
    pub(super) fn keep_only_callee_saved(&mut self, preserved_mask: CalleeSavedSet) {
        let kept = preserved_mask.bits();
        for (idx, slot) in self.0.iter_mut().enumerate() {
            if idx >= 8 || (kept & (1 << idx)) == 0 {
                *slot = KnownValue::Unknown;
            }
        }
    }

    pub(super) fn clear_low(&mut self, regs: LowRegList) {
        for reg in regs.iter() {
            self.set(reg, KnownValue::Unknown);
        }
    }
}

pub(super) fn eval_add_sub(lhs: KnownValue, rhs: KnownValue, sub: bool) -> KnownValue {
    match (lhs.as_const(), rhs.as_const()) {
        (Some(a), Some(b)) => KnownValue::Constant(if sub {
            a.wrapping_sub(b)
        } else {
            a.wrapping_add(b)
        }),
        _ => KnownValue::Unknown,
    }
}

pub(super) fn eval_shift_imm(val: KnownValue, op: ShiftOp, imm: u32) -> KnownValue {
    val.as_const().map_or(KnownValue::Unknown, |v| {
        KnownValue::Constant(match op {
            ShiftOp::Lsl | ShiftOp::Lsr if imm >= 32 => 0,
            ShiftOp::Lsl => v.wrapping_shl(imm),
            ShiftOp::Lsr => v.wrapping_shr(imm),
            ShiftOp::Asr => v.cast_signed().wrapping_shr(imm.min(31)).cast_unsigned(),
        })
    })
}

pub(super) fn eval_alu_reg(op: AluOp, a: KnownValue, b: KnownValue) -> KnownValue {
    match op {
        AluOp::And => b.as_const().map_or_else(
            || {
                a.as_const()
                    .map_or(KnownValue::Unknown, |mask| b.and_mask(mask))
            },
            |mask| a.and_mask(mask),
        ),
        AluOp::Eor => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => KnownValue::Constant(x ^ y),
            _ => KnownValue::Unknown,
        },
        AluOp::Lsl => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => {
                let shift = y & 0xff;
                KnownValue::Constant(if shift >= 32 { 0 } else { x << shift })
            }
            _ => KnownValue::Unknown,
        },
        AluOp::Lsr => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => {
                let shift = y & 0xff;
                KnownValue::Constant(if shift >= 32 { 0 } else { x >> shift })
            }
            _ => KnownValue::Unknown,
        },
        AluOp::Asr => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => {
                let shift = (y & 0xff).min(31);
                KnownValue::Constant(x.cast_signed().wrapping_shr(shift).cast_unsigned())
            }
            _ => KnownValue::Unknown,
        },
        AluOp::Rsb => b.as_const().map_or(KnownValue::Unknown, |y| {
            KnownValue::Constant(0u32.wrapping_sub(y))
        }),
        AluOp::Orr => b.as_const().map_or_else(
            || {
                a.as_const()
                    .map_or(KnownValue::Unknown, |mask| b.or_mask(mask))
            },
            |mask| a.or_mask(mask),
        ),
        AluOp::Mul => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => KnownValue::Constant(x.wrapping_mul(y)),
            _ => KnownValue::Unknown,
        },
        AluOp::Bic => b
            .as_const()
            .map_or(KnownValue::Unknown, |mask| a.and_mask(!mask)),
        AluOp::Mvn => b
            .as_const()
            .map_or(KnownValue::Unknown, |y| KnownValue::Constant(!y)),
        // Flags-only instructions leave the destination register unchanged.
        AluOp::Tst | AluOp::Cmn => a,
        // Carry-dependent ops and rotates are conservatively treated as unknown.
        AluOp::Adc | AluOp::Sbc | AluOp::Ror => KnownValue::Unknown,
    }
}

pub(super) fn eval_extend(op: ExtendOp, val: KnownValue) -> KnownValue {
    val.as_const().map_or(KnownValue::Unknown, |v| {
        let bytes = v.to_le_bytes();
        KnownValue::Constant(match op {
            ExtendOp::Sxth => {
                let lo = u16::from_le_bytes([bytes[0], bytes[1]]);
                i32::from(lo.cast_signed()).cast_unsigned()
            }
            ExtendOp::Sxtb => i32::from(bytes[0].cast_signed()).cast_unsigned(),
            ExtendOp::Uxth => v & 0xffff,
            ExtendOp::Uxtb => v & 0xff,
        })
    })
}

/// Apply an instruction whose register effect is independent of image memory or policy checks.
/// Returns the callee-saved registers it writes.
pub(super) fn step_pure_alu(insn: Insn, regs: &mut RegFile) -> Option<CalleeSavedSet> {
    let written = match insn {
        Insn::MovImm { rd, imm } => {
            regs.set(rd, KnownValue::Constant(imm));
            rd.callee_saved_bit()
        }
        Insn::AddSubImm { rd, rn, imm, op } => {
            regs.set(
                rd,
                eval_add_sub(regs.get(rn), KnownValue::Constant(imm), op == ArithOp::Sub),
            );
            rd.callee_saved_bit()
        }
        Insn::AddSubReg { rd, rn, rm, op } => {
            regs.set(
                rd,
                eval_add_sub(regs.get(rn), regs.get(rm), op == ArithOp::Sub),
            );
            rd.callee_saved_bit()
        }
        Insn::ShiftImm { op, rd, rm, imm } => {
            regs.set(rd, eval_shift_imm(regs.get(rm), op, imm));
            rd.callee_saved_bit()
        }
        Insn::AluReg { op, rd, rm } => {
            regs.set(rd, eval_alu_reg(op, regs.get(rd), regs.get(rm)));
            match op {
                AluOp::Tst | AluOp::Cmn => 0,
                _ => rd.callee_saved_bit(),
            }
        }
        Insn::AddHigh { rd, rm } => {
            regs.set(rd, eval_add_sub(regs.get(rd), regs.get(rm), false));
            rd.callee_saved_bit()
        }
        Insn::MovHigh { rd, rm } => {
            regs.set(rd, regs.get(rm));
            rd.callee_saved_bit()
        }
        Insn::Extend { op, rd, rm } => {
            regs.set(rd, eval_extend(op, regs.get(rm)));
            rd.callee_saved_bit()
        }
        Insn::Adr { rd, addr } => {
            regs.set(rd, KnownValue::Constant(addr));
            rd.callee_saved_bit()
        }
        _ => return None,
    };
    Some(CalleeSavedSet::from_bits(written))
}
