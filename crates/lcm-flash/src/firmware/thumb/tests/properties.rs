use super::*;
use proptest::prelude::*;

proptest! {
    #[test]
    fn decode_never_panics_and_obeys_length_contract(
        pc in any::<u32>(),
        bytes in proptest::collection::vec(any::<u8>(), 0..=16),
    ) {
        let (insn, len) = decode(pc, &bytes);
        if bytes.len() < 2 {
            prop_assert_eq!((insn, len), (Insn::Other, 2));
        } else {
            prop_assert!(len == 2 || len == 4, "unexpected len={len}");
            prop_assert!(len <= bytes.len(), "len={len} > bytes.len()={}", bytes.len());
        }
    }

    #[test]
    fn round_trips_arbitrary_in_range_bl(
        pc in (0x00ff_fffcu32..=0x7fff_fffcu32).prop_map(|v| v & !1),
        offset_hw in -8_388_608i32..=8_388_607i32,
    ) {
        let target_i64 = i64::from(pc) + 4 + i64::from(offset_hw) * 2;
        let target = u32::try_from(target_i64).unwrap();
        let (hw1, hw2) = encode_bl(pc, target);
        prop_assert!(is_thumb32_prefix(hw1));
        prop_assert_eq!(
            decode_pair(pc, hw1, hw2),
            (Insn::BranchLink { target: Some(target) }, 4)
        );
    }

    #[test]
    fn round_trips_mov_shift_add_sub_and_branches(
        pc in (0x0000_0100u32..=0x7fff_fe00u32).prop_map(|v| v & !1),
        rd in 0u16..8,
        rn in 0u16..8,
        imm8 in 0u16..=255,
        imm5 in 0u16..=31,
        imm3 in 0u16..=7,
        cond in 0u16..=13,
        b11_off in -1024i32..=1023i32,
        b8_off in -128i32..=127i32,
    ) {
        // MOVS rd, #imm8
        let mov_hw = 0x2000 | (rd << 8) | imm8;
        prop_assert_eq!(
            decode_hw(pc, mov_hw),
            (Insn::MovImm { rd: Reg(rd as u8), imm: u32::from(imm8) }, 2)
        );

        // LSLS / LSRS / ASRS rd, rn, #imm5 (0 -> 32 for LSR/ASR)
        let lsl_hw = (rn << 3) | rd | (imm5 << 6);
        prop_assert_eq!(
            decode_hw(pc, lsl_hw),
            (Insn::ShiftImm { op: ShiftOp::Lsl, rd: Reg(rd as u8), rm: Reg(rn as u8), imm: u32::from(imm5) }, 2)
        );
        let lsr_hw = 0x0800 | (rn << 3) | rd | (imm5 << 6);
        let lsr_imm = if imm5 == 0 { 32 } else { u32::from(imm5) };
        prop_assert_eq!(
            decode_hw(pc, lsr_hw),
            (Insn::ShiftImm { op: ShiftOp::Lsr, rd: Reg(rd as u8), rm: Reg(rn as u8), imm: lsr_imm }, 2)
        );
        let asr_hw = 0x1000 | (rn << 3) | rd | (imm5 << 6);
        let asr_imm = if imm5 == 0 { 32 } else { u32::from(imm5) };
        prop_assert_eq!(
            decode_hw(pc, asr_hw),
            (Insn::ShiftImm { op: ShiftOp::Asr, rd: Reg(rd as u8), rm: Reg(rn as u8), imm: asr_imm }, 2)
        );

        // ADDS/SUBS rd, rn, #imm3
        let add3 = 0x1c00 | (imm3 << 6) | (rn << 3) | rd;
        prop_assert_eq!(
            decode_hw(pc, add3),
            (Insn::AddSubImm { rd: Reg(rd as u8), rn: Reg(rn as u8), imm: u32::from(imm3), sub: false }, 2)
        );
        let sub3 = 0x1e00 | (imm3 << 6) | (rn << 3) | rd;
        prop_assert_eq!(
            decode_hw(pc, sub3),
            (Insn::AddSubImm { rd: Reg(rd as u8), rn: Reg(rn as u8), imm: u32::from(imm3), sub: true }, 2)
        );

        // Unconditional B imm11
        let b11_hw = 0xe000 | ((b11_off as u16) & 0x07ff);
        let b11_target = u32::try_from(i64::from(pc) + 4 + i64::from(b11_off) * 2).ok();
        prop_assert_eq!(decode_hw(pc, b11_hw), (Insn::Branch { target: b11_target }, 2));

        // Conditional B<cond> imm8
        let b8_hw = 0xd000 | (cond << 8) | ((b8_off as u16) & 0x00ff);
        let b8_target = u32::try_from(i64::from(pc) + 4 + i64::from(b8_off) * 2).ok();
        prop_assert_eq!(decode_hw(pc, b8_hw), (Insn::BranchCond { target: b8_target }, 2));
    }

    #[test]
    fn round_trips_literal_adr_stores_and_reg_lists(
        pc in (0x0800_0000u32..=0x0800_3ffeu32).prop_map(|v| v & !1),
        rt in 0u16..8,
        rn in 0u16..8,
        imm5 in 0u16..=31,
        imm8 in 0u16..=255,
        mask in 1u16..=0xff,
        lr_or_pc in any::<bool>(),
    ) {
        let pc_aligned = (pc.wrapping_add(4)) & !3;

        // LDR literal
        let ldr_lit_hw = 0x4800 | (rt << 8) | imm8;
        prop_assert_eq!(
            decode_hw(pc, ldr_lit_hw),
            (Insn::LdrLiteral { rt: Reg(rt as u8), pool_addr: pc_aligned + u32::from(imm8) * 4 }, 2)
        );

        // ADR
        let adr_hw = 0xa000 | (rt << 8) | imm8;
        prop_assert_eq!(
            decode_hw(pc, adr_hw),
            (Insn::Adr { rd: Reg(rt as u8), addr: pc_aligned + u32::from(imm8) * 4 }, 2)
        );

        // STR / STRB / STRH immediate
        let str_w = 0x6000 | (imm5 << 6) | (rn << 3) | rt;
        prop_assert_eq!(
            decode_hw(pc, str_w),
            (Insn::StrImm { rt: Reg(rt as u8), rn: Reg(rn as u8), offset: u32::from(imm5) * 4, width: Width::Word }, 2)
        );
        let str_b = 0x7000 | (imm5 << 6) | (rn << 3) | rt;
        prop_assert_eq!(
            decode_hw(pc, str_b),
            (Insn::StrImm { rt: Reg(rt as u8), rn: Reg(rn as u8), offset: u32::from(imm5), width: Width::Byte }, 2)
        );
        let str_h = 0x8000 | (imm5 << 6) | (rn << 3) | rt;
        prop_assert_eq!(
            decode_hw(pc, str_h),
            (Insn::StrImm { rt: Reg(rt as u8), rn: Reg(rn as u8), offset: u32::from(imm5) * 2, width: Width::Half }, 2)
        );

        // PUSH / POP / STMIA / LDMIA
        let push_hw = 0xb400 | (u16::from(lr_or_pc) << 8) | mask;
        prop_assert_eq!(
            decode_hw(pc, push_hw),
            (Insn::Push { regs: LowRegList::from_u16(mask), push_lr: lr_or_pc }, 2)
        );
        let pop_hw = 0xbc00 | (u16::from(lr_or_pc) << 8) | mask;
        prop_assert_eq!(
            decode_hw(pc, pop_hw),
            (Insn::Pop { regs: LowRegList::from_u16(mask), pop_pc: lr_or_pc }, 2)
        );
        let stmia_hw = 0xc000 | (rn << 8) | mask;
        prop_assert_eq!(
            decode_hw(pc, stmia_hw),
            (Insn::Stmia { rn: Reg(rn as u8), regs: LowRegList::from_u16(mask) }, 2)
        );
        let ldmia_hw = 0xc800 | (rn << 8) | mask;
        prop_assert_eq!(
            decode_hw(pc, ldmia_hw),
            (Insn::Ldmia { rn: Reg(rn as u8), regs: LowRegList::from_u16(mask) }, 2)
        );
    }
}
