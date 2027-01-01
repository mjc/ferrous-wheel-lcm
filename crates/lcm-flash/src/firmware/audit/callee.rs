use super::policy::step_ldmia;
use super::*;

/// Interprocedural summary of a direct `BL` callee's effect on `r4..=r7` and
/// the caller's stack frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CalleeSummary {
    /// Subset of `r4..=r7` (bits `4..=7`) statically proven unchanged on every
    /// return path from this callee.
    pub(super) preserved: CalleeSavedSet,
    /// `true` iff every store executed by the callee is proven to target MMIO
    /// (`>= PERIPH_START`) or strictly below its own entry `SP`, so it cannot
    /// tamper with a caller's saved `PUSH` frame.
    pub(super) stack_safe: bool,
}

const MAX_CALLEE_INSNS: usize = 256;
const MAX_CALLEE_DEPTH: usize = 4;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CalleeSavedSet(u8);

impl CalleeSavedSet {
    pub(super) const ALL: Self = Self(0xf0);
    pub(super) const EMPTY: Self = Self(0);

    pub(super) const fn from_bits(bits: u8) -> Self {
        Self(bits & Self::ALL.0)
    }
    pub(super) const fn bits(self) -> u8 {
        self.0
    }
    pub(super) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub(super) const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
    pub(super) const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// Statically prove which of `r4..=r7` a direct `BL` target preserves on every
/// reachable return path. Never trusts AAPCS blindly; fails closed to
/// [`CalleeSummary::default`] (`preserved = 0, stack_safe = false`) on any
/// unmodeled instruction, stack mismatch, indirect jump, or non-MMIO/non-local
/// store that could overwrite saved stack slots.
pub(super) fn prove_callee_summary(
    image: &Image<'_>,
    map: &ImageMap,
    target_addr: u32,
    depth: usize,
    cache: &mut std::collections::HashMap<u32, CalleeSummary>,
) -> CalleeSummary {
    if let Some(&cached) = cache.get(&target_addr) {
        return cached;
    }
    if depth >= MAX_CALLEE_DEPTH {
        return CalleeSummary::default();
    }
    // Insert a conservative placeholder before recursing to break call cycles safely.
    cache.insert(target_addr, CalleeSummary::default());
    let summary = compute_callee_summary(image, map, target_addr, depth, cache);
    cache.insert(target_addr, summary);
    summary
}

fn compute_callee_summary(
    image: &Image<'_>,
    map: &ImageMap,
    target_addr: u32,
    depth: usize,
    cache: &mut std::collections::HashMap<u32, CalleeSummary>,
) -> CalleeSummary {
    let Some(entry_off) = image.code_addr_to_offset(target_addr) else {
        return CalleeSummary::default();
    };
    if map.is_pool[entry_off] {
        return CalleeSummary::default();
    }

    let (first_insn, first_len) = image.decode_at(entry_off);
    let (entry_push_regs, saved_mask, entry_push_lr, start_off) = match first_insn {
        Insn::Push {
            regs,
            push_lr: true,
        } => (
            regs,
            CalleeSavedSet::from_bits(regs.bits()),
            true,
            entry_off + first_len,
        ),
        _ => (
            LowRegList::from_u16(0),
            CalleeSavedSet::EMPTY,
            false,
            entry_off,
        ),
    };

    let mut visited = std::collections::HashMap::<usize, u32>::new();
    let mut worklist = Vec::<(usize, u32, RegFile)>::new();
    worklist.push((start_off, 0, RegFile::new()));

    let mut written_mask = CalleeSavedSet::EMPTY;
    let mut restored_mask = saved_mask;
    let mut stack_safe = true;
    let mut saw_return = false;

    while let Some((mut off, mut sp_delta, mut regs)) = worklist.pop() {
        loop {
            if off + 2 > image.code_end || map.is_pool[off] {
                return CalleeSummary::default();
            }
            if let Some(&prev_sp) = visited.get(&off) {
                if prev_sp != sp_delta {
                    return CalleeSummary::default();
                }
                break;
            }
            if visited.len() >= MAX_CALLEE_INSNS {
                return CalleeSummary::default();
            }
            visited.insert(off, sp_delta);

            let (insn, len) = image.decode_at(off);
            match insn {
                Insn::NoRegWrite => {}
                Insn::AddSubSpImm { imm, op } => {
                    let next = if op == ArithOp::Sub {
                        sp_delta.checked_add(imm)
                    } else {
                        sp_delta.checked_sub(imm)
                    };
                    let Some(next) = next else {
                        return CalleeSummary::default();
                    };
                    sp_delta = next;
                }
                Insn::StrSp { offset, .. } => {
                    if offset.checked_add(4).is_none_or(|end| end > sp_delta) {
                        stack_safe = false;
                    }
                }
                Insn::StrImm { rn, offset, .. } => {
                    let mmio = regs
                        .get(rn)
                        .as_const()
                        .and_then(|base| base.checked_add(offset))
                        .is_some_and(|addr| addr >= PERIPH_START);
                    if !mmio {
                        stack_safe = false;
                    }
                }
                Insn::StrReg { rn, rm, .. } => {
                    let mmio = eval_add_sub(regs.get(rn), regs.get(rm), false)
                        .as_const()
                        .is_some_and(|addr| addr >= PERIPH_START);
                    if !mmio {
                        stack_safe = false;
                    }
                }
                Insn::Stmia {
                    rn,
                    regs: store_regs,
                } => {
                    let mmio = regs
                        .get(rn)
                        .as_const()
                        .is_some_and(|addr| addr >= PERIPH_START);
                    if !mmio {
                        stack_safe = false;
                    }
                    written_mask =
                        written_mask.union(CalleeSavedSet::from_bits(rn.callee_saved_bit()));
                    let next = regs.get(rn).as_const().map_or(KnownValue::Unknown, |a| {
                        KnownValue::Constant(a.wrapping_add(store_regs.count() * 4))
                    });
                    regs.set(rn, next);
                }
                Insn::MovImm { .. }
                | Insn::AddSubImm { .. }
                | Insn::AddSubReg { .. }
                | Insn::ShiftImm { .. }
                | Insn::AluReg { .. }
                | Insn::AddHigh { .. }
                | Insn::MovHigh { .. }
                | Insn::Extend { .. }
                | Insn::Adr { .. } => {
                    if insn.writes_forbidden_callee_register() {
                        return CalleeSummary::default();
                    }
                    let Some(written) = step_pure_alu(insn, &mut regs) else {
                        return CalleeSummary::default();
                    };
                    written_mask = written_mask.union(written);
                }
                Insn::AddSpImm { rd } | Insn::LdrSp { rt: rd } => {
                    written_mask =
                        written_mask.union(CalleeSavedSet::from_bits(rd.callee_saved_bit()));
                    regs.set(rd, KnownValue::Unknown);
                }
                Insn::LdrLiteral { rt, pool_addr } => {
                    written_mask =
                        written_mask.union(CalleeSavedSet::from_bits(rt.callee_saved_bit()));
                    let value = image
                        .addr_to_offset(pool_addr, 4)
                        .and_then(|poff| image.read_u32_le(poff))
                        .map_or(KnownValue::Unknown, KnownValue::Constant);
                    regs.set(rt, value);
                }
                Insn::LdrReg { rt, .. } | Insn::LdrImm { rt, .. } => {
                    written_mask =
                        written_mask.union(CalleeSavedSet::from_bits(rt.callee_saved_bit()));
                    regs.set(rt, KnownValue::Unknown);
                }
                Insn::Ldmia {
                    rn,
                    regs: load_regs,
                } => {
                    written_mask = written_mask
                        .union(CalleeSavedSet::from_bits(load_regs.bits()))
                        .union(CalleeSavedSet::from_bits(rn.callee_saved_bit()));
                    step_ldmia(&mut regs, rn, load_regs);
                }
                Insn::Pop {
                    regs: pop_regs,
                    pop_pc: true,
                } => {
                    if !entry_push_lr || sp_delta != 0 || pop_regs != entry_push_regs {
                        return CalleeSummary::default();
                    }
                    let popped = CalleeSavedSet::from_bits(pop_regs.bits());
                    // Any popped register is written from memory, so it only counts as
                    // preserved if it was saved at entry AND the stack frame stayed intact.
                    written_mask = written_mask.union(popped);
                    restored_mask = restored_mask.intersect(popped);
                    saw_return = true;
                    break;
                }
                Insn::BranchExchange {
                    rm,
                    kind: CallKind::Tail,
                } if rm == Reg::LR && !entry_push_lr && sp_delta == 0 => {
                    restored_mask = CalleeSavedSet::EMPTY;
                    saw_return = true;
                    break;
                }
                Insn::BranchCond { target } => {
                    let Some(branch_off) = target.and_then(|a| image.code_addr_to_offset(a)) else {
                        return CalleeSummary::default();
                    };
                    worklist.push((branch_off, sp_delta, RegFile::new()));
                }
                Insn::Branch { target } => {
                    let Some(branch_off) = target.and_then(|a| image.code_addr_to_offset(a)) else {
                        return CalleeSummary::default();
                    };
                    off = branch_off;
                    regs.clear_all();
                    continue;
                }
                Insn::BranchLink { target } => {
                    let sub = target.map_or_else(CalleeSummary::default, |addr| {
                        prove_callee_summary(image, map, addr, depth + 1, cache)
                    });
                    written_mask = written_mask.union(CalleeSavedSet::ALL.without(sub.preserved));
                    stack_safe &= sub.stack_safe;
                    regs.keep_only_callee_saved(sub.preserved);
                }
                Insn::Push { .. }
                | Insn::Pop { pop_pc: false, .. }
                | Insn::BranchExchange { .. }
                | Insn::Other => return CalleeSummary::default(),
            }
            off += len;
        }
    }

    if !saw_return {
        return CalleeSummary::default();
    }
    let untouched = CalleeSavedSet::ALL.without(written_mask);
    let saved_and_restored = if stack_safe {
        saved_mask.intersect(restored_mask)
    } else {
        CalleeSavedSet::EMPTY
    };
    CalleeSummary {
        preserved: untouched.union(saved_and_restored),
        stack_safe,
    }
}

impl Insn {
    fn writes_forbidden_callee_register(self) -> bool {
        match self {
            Self::MovImm { rd, .. }
            | Self::AddSubImm { rd, .. }
            | Self::AddSubReg { rd, .. }
            | Self::AddHigh { rd, .. }
            | Self::MovHigh { rd, .. } => rd.index() == 13 || rd.index() == 15,
            _ => false,
        }
    }
}
