use super::*;
use proptest::prelude::*;

fn alu_op_strategy() -> impl Strategy<Value = AluOp> {
    prop::sample::select(vec![
        AluOp::And,
        AluOp::Eor,
        AluOp::Lsl,
        AluOp::Lsr,
        AluOp::Asr,
        AluOp::Adc,
        AluOp::Sbc,
        AluOp::Ror,
        AluOp::Tst,
        AluOp::Rsb,
        AluOp::Cmn,
        AluOp::Orr,
        AluOp::Mul,
        AluOp::Bic,
        AluOp::Mvn,
    ])
}

fn shift_op_strategy() -> impl Strategy<Value = ShiftOp> {
    prop::sample::select(vec![ShiftOp::Lsl, ShiftOp::Lsr, ShiftOp::Asr])
}

fn extend_op_strategy() -> impl Strategy<Value = ExtendOp> {
    prop::sample::select(vec![
        ExtendOp::Sxth,
        ExtendOp::Sxtb,
        ExtendOp::Uxth,
        ExtendOp::Uxtb,
    ])
}

proptest! {
    #[test]
    fn eval_add_sub_matches_wrapping_arithmetic(
        a in any::<u32>(),
        b in any::<u32>(),
        sub in any::<bool>(),
    ) {
        let expected = if sub { a.wrapping_sub(b) } else { a.wrapping_add(b) };
        prop_assert_eq!(
            eval_add_sub(KnownValue::Constant(a), KnownValue::Constant(b), sub),
            KnownValue::Constant(expected)
        );
        prop_assert_eq!(
            eval_add_sub(KnownValue::Unknown, KnownValue::Constant(b), sub),
            KnownValue::Unknown
        );
        prop_assert_eq!(
            eval_add_sub(KnownValue::Constant(a), KnownValue::Unknown, sub),
            KnownValue::Unknown
        );
    }

    #[test]
    fn eval_shift_imm_matches_armv6m_semantics(
        val in any::<u32>(),
        op in shift_op_strategy(),
        imm in 0u32..=32,
    ) {
        let expected = match op {
            ShiftOp::Lsl if imm >= 32 => 0,
            ShiftOp::Lsr if imm >= 32 => 0,
            ShiftOp::Lsl => val.wrapping_shl(imm),
            ShiftOp::Lsr => val.wrapping_shr(imm),
            ShiftOp::Asr => val.cast_signed().wrapping_shr(imm.min(31)).cast_unsigned(),
        };
        prop_assert_eq!(
            eval_shift_imm(KnownValue::Constant(val), op, imm),
            KnownValue::Constant(expected)
        );
        prop_assert_eq!(
            eval_shift_imm(KnownValue::Unknown, op, imm),
            KnownValue::Unknown
        );
    }

    #[test]
    fn eval_alu_reg_matches_armv6m_semantics(
        op in alu_op_strategy(),
        a in any::<u32>(),
        b in any::<u32>(),
    ) {
        let expected = match op {
            AluOp::And => KnownValue::Constant(a & b),
            AluOp::Eor => KnownValue::Constant(a ^ b),
            AluOp::Lsl => KnownValue::Constant(if (b & 0xff) >= 32 { 0 } else { a << (b & 0xff) }),
            AluOp::Lsr => KnownValue::Constant(if (b & 0xff) >= 32 { 0 } else { a >> (b & 0xff) }),
            AluOp::Asr => KnownValue::Constant(
                a.cast_signed().wrapping_shr((b & 0xff).min(31)).cast_unsigned()
            ),
            AluOp::Rsb => KnownValue::Constant(0u32.wrapping_sub(b)),
            AluOp::Orr => KnownValue::Constant(a | b),
            AluOp::Mul => KnownValue::Constant(a.wrapping_mul(b)),
            AluOp::Bic => KnownValue::Constant(a & !b),
            AluOp::Mvn => KnownValue::Constant(!b),
            AluOp::Tst | AluOp::Cmn => KnownValue::Constant(a),
            AluOp::Adc | AluOp::Sbc | AluOp::Ror => KnownValue::Unknown,
        };
        prop_assert_eq!(
            eval_alu_reg(op, KnownValue::Constant(a), KnownValue::Constant(b)),
            expected
        );
    }

    #[test]
    fn eval_extend_matches_integer_casts(
        op in extend_op_strategy(),
        val in any::<u32>(),
    ) {
        let expected = match op {
            ExtendOp::Sxth => i32::from(val as u16 as i16) as u32,
            ExtendOp::Sxtb => i32::from(val as u8 as i8) as u32,
            ExtendOp::Uxth => u32::from(val as u16),
            ExtendOp::Uxtb => u32::from(val as u8),
        };
        prop_assert_eq!(
            eval_extend(op, KnownValue::Constant(val)),
            KnownValue::Constant(expected)
        );
    }

    #[test]
    fn rmw_modified_register_is_sound_abstract_domain(
        source_addr in any::<u32>(),
        v0 in any::<u32>(),
        ops in proptest::collection::vec((any::<bool>(), any::<u32>()), 0..=16),
    ) {
        let mut abstract_val = KnownValue::from_load(source_addr);
        let mut concrete_val = v0;
        let mut prev_modified = 0u32;

        for (is_or, mask) in ops {
            if is_or {
                abstract_val = abstract_val.or_mask(mask);
                concrete_val |= mask;
            } else {
                abstract_val = abstract_val.and_mask(mask);
                concrete_val &= mask;
            }
            let KnownValue::ModifiedRegister(rmw) = abstract_val else {
                prop_assert!(false, "expected ModifiedRegister");
                unreachable!();
            };
            prop_assert_eq!(rmw.source_addr, source_addr);
            // modified_bits grows monotonically.
            prop_assert_eq!(rmw.modified_bits & prev_modified, prev_modified);
            prev_modified = rmw.modified_bits;
            // Every forced-one bit must be tracked as modified.
            prop_assert_eq!(rmw.forced_ones & !rmw.modified_bits, 0);
            // Soundness against concrete execution.
            prop_assert_eq!((concrete_val ^ v0) & !rmw.modified_bits, 0);
            prop_assert_eq!(concrete_val & rmw.forced_ones, rmw.forced_ones);
        }
    }

    #[test]
    fn verify_binary_rejects_short_and_overflowing_images_and_never_panics(
        base in prop_oneof![
            3 => any::<u32>(),
            1 => (u32::MAX - 96)..=u32::MAX,
        ],
        bytes in proptest::collection::vec(any::<u8>(), 0..=96),
        is_app in any::<bool>(),
    ) {
        let policy = if is_app { Policy::App } else { Policy::Standalone };
        let res = verify_binary(policy, base, &bytes);
        if bytes.len() < 8 {
            prop_assert_eq!(res, Err(AuditError::BinaryTooShort { len: bytes.len() }));
        } else if u32::try_from(bytes.len()).ok().and_then(|l| base.checked_add(l)).is_none() {
            prop_assert_eq!(
                res,
                Err(AuditError::AddressRangeOverflow {
                    base,
                    len: bytes.len(),
                })
            );
        }
    }

    #[test]
    fn standalone_swd_moder_rmw_policy_matches_pin_mask(
        use_gpiod in any::<bool>(),
        mask in prop_oneof![
            2 => any::<u32>().prop_map(|m| m & !HK32_SWD_MOD_MASK),
            2 => any::<u32>().prop_map(|m| m | HK32_SWD_MOD_MASK),
            2 => any::<u32>(),
        ],
    ) {
        // Skip masks that collide with forbidden literal-pool words in Pass 2.
        prop_assume!(!(OPT_BYTES_BASE..OPT_BYTES_WORD_END).contains(&mask));
        prop_assume!(mask != FLASH_OPTKEYR);
        prop_assume!(!(IOMUX_BASE..IOMUX_END).contains(&mask));
        prop_assume!(mask != STM32F4_OPT_KEY1 && mask != STM32F4_OPT_KEY2);

        let (port_base, expected_pin) = if use_gpiod {
            (GPIOD_BASE, "PD5 (SWDIO)")
        } else {
            (GPIOB_BASE, "PB5 (SWCLK)")
        };
        let img = build_thumb_image(
            FLASH_BASE,
            None,
            &[0x4802, 0x6801, 0x4a02, 0x4391, 0x6001, 0xe7fe],
            &[port_base, mask],
        );
        let res = verify_binary(Policy::Standalone, FLASH_BASE, &img);
        if (mask & HK32_SWD_MOD_MASK) == 0 {
            prop_assert!(res.is_ok(), "unexpected rejection for mask={mask:#x}: {res:?}");
        } else {
            prop_assert!(matches!(
                res,
                Err(AuditError::ForbiddenSwdReadModifyWrite {
                    pin_name,
                    register: GpioRegister::Moder,
                    ..
                }) if pin_name == expected_pin
            ), "expected SWD RMW error for mask={mask:#x}, got {res:?}");
        }
    }

    #[test]
    fn app_gpioc_bsrr_policy_matches_pc5_bit(val in any::<u32>()) {
        prop_assume!(!(OPT_BYTES_BASE..OPT_BYTES_WORD_END).contains(&val));
        prop_assume!(val != FLASH_OPTKEYR);
        prop_assume!(!(IOMUX_BASE..IOMUX_END).contains(&val));
        prop_assume!(val != STM32F4_OPT_KEY1 && val != STM32F4_OPT_KEY2);
        prop_assume!(!(SYSCFG_BASE..SYSCFG_END).contains(&val));

        // ldr r0, [pc, #4] (GPIOC_BASE); ldr r1, [pc, #4] (val); str r1, [r0, #0x18]; b .
        let img = build_thumb_image(
            APP_BASE,
            Some(APP_MARKER),
            &[0x4801, 0x4902, 0x6181, 0xe7fe],
            &[GPIOC_BASE, val],
        );
        let res = verify_binary(Policy::App, APP_BASE, &img);
        if (val & CHARGER_ENABLE_PIN.bit()) == 0 {
            prop_assert!(res.is_ok(), "unexpected rejection for val={val:#x}: {res:?}");
        } else {
            prop_assert!(matches!(
                res,
                Err(AuditError::ForbiddenAppGpiocBsrrWrite { .. })
            ), "expected PC5 BSRR error for val={val:#x}, got {res:?}");
        }
    }

    #[test]
    fn app_flash_cr_constant_policy_matches_allowed_bits(
        val in prop_oneof![
            2 => prop::sample::select(vec![
                0u32,
                flash::CR_STRT,
                flash::CR_LOCK,
                flash::CR_STRT | flash::CR_LOCK,
                flash::CR_PG,
                flash::CR_PER,
                FlashCrOptionBits::OPTPG.bits(),
                FlashCrOptionBits::OPTER.bits(),
                FlashCrOptionBits::OPTWRE.bits(),
                FlashCrOptionBits::OBL_LAUNCH.bits(),
                flash::CR_STRT | FlashCrOptionBits::OPTPG.bits(),
            ]),
            2 => any::<u32>(),
        ],
    ) {
        prop_assume!(!(OPT_BYTES_BASE..OPT_BYTES_WORD_END).contains(&val));
        prop_assume!(val != FLASH_OPTKEYR);
        prop_assume!(!(IOMUX_BASE..IOMUX_END).contains(&val));
        prop_assume!(val != STM32F4_OPT_KEY1 && val != STM32F4_OPT_KEY2);
        prop_assume!(!(SYSCFG_BASE..SYSCFG_END).contains(&val));

        // ldr r0, [pc, #4] (FLASH_CR); ldr r1, [pc, #4] (val); str r1, [r0, #0]; b .
        let img = build_thumb_image(
            APP_BASE,
            Some(APP_MARKER),
            &[0x4801, 0x4902, 0x6001, 0xe7fe],
            &[FLASH_CR, val],
        );
        let res = verify_binary(Policy::App, APP_BASE, &img);
        let opt_bits = FlashCrOptionBits::from_bits_truncate(val);
        if !opt_bits.is_empty() {
            let matched = matches!(
                res,
                Err(AuditError::ForbiddenFlashCrOptionBits { bits, .. }) if bits == opt_bits
            );
            prop_assert!(matched, "expected opt bits {:?}, got {:?}", opt_bits, res);
        } else if (val & !APP_ALLOWED_FLASH_CR_BITS) != 0 {
            let matched = matches!(res, Err(AuditError::ForbiddenAppFlashCrWrite { .. }));
            prop_assert!(matched, "expected ForbiddenAppFlashCrWrite, got {:?}", res);
        } else {
            prop_assert!(res.is_ok(), "unexpected rejection for val={:#x}: {:?}", val, res);
        }
    }
}
