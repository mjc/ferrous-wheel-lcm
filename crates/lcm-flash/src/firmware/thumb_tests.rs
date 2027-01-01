use super::*;

fn decode_hw(pc: u32, hw: u16) -> (Insn, usize) {
    decode(pc, &hw.to_le_bytes())
}

fn decode_pair(pc: u32, hw1: u16, hw2: u16) -> (Insn, usize) {
    let [a, b] = hw1.to_le_bytes();
    let [c, d] = hw2.to_le_bytes();
    decode(pc, &[a, b, c, d])
}

fn encode_bl(pc: u32, target: u32) -> (u16, u16) {
    let off = i64::from(target) - (i64::from(pc) + 4);
    assert_eq!(off % 2, 0);
    let raw = i32::try_from(off).unwrap().cast_unsigned();
    let s = (raw >> 24) & 1;
    let i1 = (raw >> 23) & 1;
    let i2 = (raw >> 22) & 1;
    let j1 = (!(i1 ^ s)) & 1;
    let j2 = (!(i2 ^ s)) & 1;
    let imm10 = (raw >> 12) & 0x03ff;
    let imm11 = (raw >> 1) & 0x07ff;
    let hw1 = 0xf000u16 | ((s as u16) << 10) | (imm10 as u16);
    let hw2 = 0xd000u16 | ((j1 as u16) << 13) | ((j2 as u16) << 11) | (imm11 as u16);
    (hw1, hw2)
}

#[test]
fn decodes_core_alu_and_immediate_forms() {
    assert_eq!(
        decode_hw(0x0800_0010, 0x2048),
        (
            Insn::MovImm {
                rd: Reg::R0,
                imm: 0x48,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x0600),
        (
            Insn::ShiftImm {
                op: ShiftOp::Lsl,
                rd: Reg::R0,
                rm: Reg::R0,
                imm: 24,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x0800), // LSRS r0, r0, #0 -> shift by 32
        (
            Insn::ShiftImm {
                op: ShiftOp::Lsr,
                rd: Reg::R0,
                rm: Reg::R0,
                imm: 32,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x1000), // ASRS r0, r0, #0 -> shift by 32
        (
            Insn::ShiftImm {
                op: ShiftOp::Asr,
                rd: Reg::R0,
                rm: Reg::R0,
                imm: 32,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x3010),
        (
            Insn::AddSubImm {
                rd: Reg::R0,
                rn: Reg::R0,
                imm: 0x10,
                op: ArithOp::Add,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x1e41),
        (
            Insn::AddSubImm {
                rd: Reg::R1,
                rn: Reg::R0,
                imm: 1,
                op: ArithOp::Sub,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x1881),
        (
            Insn::AddSubReg {
                rd: Reg::R1,
                rn: Reg::R0,
                rm: Reg::R2,
                op: ArithOp::Add,
            },
            2
        )
    );
}

#[test]
fn decodes_register_alu_forms() {
    assert_eq!(
        decode_hw(0x0800_0010, 0x4391),
        (
            Insn::AluReg {
                op: AluOp::Bic,
                rd: Reg::R1,
                rm: Reg::R2,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x4351), // MULS r1, r2, r1
        (
            Insn::AluReg {
                op: AluOp::Mul,
                rd: Reg::R1,
                rm: Reg::R2,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x4251), // RSBS r1, r2, #0
        (
            Insn::AluReg {
                op: AluOp::Rsb,
                rd: Reg::R1,
                rm: Reg::R2,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x2800),
        (Insn::NoRegWrite, 2) // CMP r0, #0
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xbf00),
        (Insn::NoRegWrite, 2) // NOP
    );
}

#[test]
fn decodes_high_regs_and_branches() {
    assert_eq!(
        decode_hw(0x0800_0010, 0x4462), // ADD r2, r12
        (
            Insn::AddHigh {
                rd: Reg::R2,
                rm: Reg::R12,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x4668), // MOV r0, sp
        (
            Insn::MovHigh {
                rd: Reg::R0,
                rm: Reg(13),
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x4770), // BX lr
        (
            Insn::BranchExchange {
                rm: Reg::LR,
                kind: CallKind::Tail,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x4798), // BLX r3
        (
            Insn::BranchExchange {
                rm: Reg(3),
                kind: CallKind::Link,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xe7fe), // B .
        (
            Insn::Branch {
                target: Some(0x0800_0010),
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xd002), // BEQ +8
        (
            Insn::BranchCond {
                target: Some(0x0800_0018),
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xd0fe), // BEQ .
        (
            Insn::BranchCond {
                target: Some(0x0800_0010),
            },
            2
        )
    );
    assert_eq!(decode_hw(0x0800_0010, 0xdf01), (Insn::Other, 2)); // SVC #1
}

#[test]
fn decodes_memory_literal_and_adr() {
    assert_eq!(
        decode_hw(0x0800_0012, 0x4801), // Align(0x0800_0016, 4) + 4 = 0x0800_0018
        (
            Insn::LdrLiteral {
                rt: Reg::R0,
                pool_addr: 0x0800_0018,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0012, 0xa202), // ADR r2, [pc, #8]
        (
            Insn::Adr {
                rd: Reg::R2,
                addr: 0x0800_001c,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xaa02), // ADD r2, sp, #8
        (Insn::AddSpImm { rd: Reg::R2 }, 2)
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x6181), // STR r1, [r0, #0x18]
        (
            Insn::StrImm {
                rt: Reg::R1,
                rn: Reg::R0,
                offset: 0x18,
                width: Width::Word,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x7081), // STRB r1, [r0, #2]
        (
            Insn::StrImm {
                rt: Reg::R1,
                rn: Reg::R0,
                offset: 2,
                width: Width::Byte,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x8041), // STRH r1, [r0, #2]
        (
            Insn::StrImm {
                rt: Reg::R1,
                rn: Reg::R0,
                offset: 2,
                width: Width::Half,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x5081), // STR r1, [r0, r2]
        (
            Insn::StrReg {
                rt: Reg::R1,
                rn: Reg::R0,
                rm: Reg::R2,
                width: Width::Word,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x5881), // LDR r1, [r0, r2]
        (
            Insn::LdrReg {
                rt: Reg::R1,
                rn: Reg::R0,
                rm: Reg::R2,
                width: Width::Word,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x9801), // LDR r0, [sp, #4]
        (Insn::LdrSp { rt: Reg::R0 }, 2)
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0x9001), // STR r0, [sp, #4]
        (
            Insn::StrSp {
                rt: Reg::R0,
                offset: 4,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xb085), // SUB sp, #20
        (
            Insn::AddSubSpImm {
                imm: 20,
                op: ArithOp::Sub
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xb005), // ADD sp, #20
        (
            Insn::AddSubSpImm {
                imm: 20,
                op: ArithOp::Add,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xb5d0), // PUSH {r4, r6, r7, lr}
        (
            Insn::Push {
                regs: LowRegList::from_u16(0xd0),
                push_lr: true,
            },
            2
        )
    );
}

#[test]
fn decodes_extend_pop_and_multi() {
    assert_eq!(
        decode_hw(0x0800_0010, 0xb209), // SXTH r1, r1
        (
            Insn::Extend {
                op: ExtendOp::Sxth,
                rd: Reg::R1,
                rm: Reg::R1,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xb289), // UXTH r1, r1
        (
            Insn::Extend {
                op: ExtendOp::Uxth,
                rd: Reg::R1,
                rm: Reg::R1,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xb2c9), // UXTB r1, r1
        (
            Insn::Extend {
                op: ExtendOp::Uxtb,
                rd: Reg::R1,
                rm: Reg::R1,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xba09), // REV r1, r1
        (Insn::Other, 2)
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xbd10), // POP {r4, pc}
        (
            Insn::Pop {
                regs: LowRegList::from_u16(0x10),
                pop_pc: true,
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xc006), // STMIA r0!, {r1, r2}
        (
            Insn::Stmia {
                rn: Reg::R0,
                regs: LowRegList::from_u16(0x06),
            },
            2
        )
    );
    assert_eq!(
        decode_hw(0x0800_0010, 0xc806), // LDMIA r0!, {r1, r2}
        (
            Insn::Ldmia {
                rn: Reg::R0,
                regs: LowRegList::from_u16(0x06),
            },
            2
        )
    );
}

#[test]
fn round_trips_forward_and_backward_bl() {
    let pc = 0x0800_0200;
    for target in [0x0800_0400, 0x0800_0080, 0x0800_3ffe, 0x0800_0204] {
        let (hw1, hw2) = encode_bl(pc, target);
        assert!(is_thumb32_prefix(hw1));
        assert_eq!(
            decode_pair(pc, hw1, hw2),
            (
                Insn::BranchLink {
                    target: Some(target),
                },
                4
            )
        );
    }
    // Truncated prefix at end of image yields length 2.
    assert_eq!(decode_hw(pc, 0xf000), (Insn::Other, 2));
    // Non-BL 32-bit Thumb-2 barrier (DSB SY: 0xf3bf 0x8f4f) yields length 4.
    assert_eq!(decode_pair(pc, 0xf3bf, 0x8f4f), (Insn::NoRegWrite, 4));
}

#[cfg(not(target_arch = "arm"))]
mod properties {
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
                (Insn::AddSubImm { rd: Reg(rd as u8), rn: Reg(rn as u8), imm: u32::from(imm3), op: ArithOp::Add }, 2)
            );
            let sub3 = 0x1e00 | (imm3 << 6) | (rn << 3) | rd;
            prop_assert_eq!(
                decode_hw(pc, sub3),
                (Insn::AddSubImm { rd: Reg(rd as u8), rn: Reg(rn as u8), imm: u32::from(imm3), op: ArithOp::Sub }, 2)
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
}
