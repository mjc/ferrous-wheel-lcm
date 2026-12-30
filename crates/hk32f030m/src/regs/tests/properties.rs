extern crate alloc;
use alloc::string::ToString;
use alloc::vec;

use proptest::prelude::*;

use super::*;

fn pin_mode_strategy() -> impl Strategy<Value = PinMode> {
    prop::sample::select(vec![
        PinMode::Input,
        PinMode::Output,
        PinMode::AlternateFunction,
        PinMode::Analog,
    ])
}

fn pull_strategy() -> impl Strategy<Value = Pull> {
    prop::sample::select(vec![Pull::None, Pull::Up, Pull::Down])
}

fn output_type_strategy() -> impl Strategy<Value = OutputType> {
    prop::sample::select(vec![OutputType::PushPull, OutputType::OpenDrain])
}

fn output_speed_strategy() -> impl Strategy<Value = OutputSpeed> {
    prop::sample::select(vec![
        OutputSpeed::Low,
        OutputSpeed::Medium,
        OutputSpeed::High,
    ])
}

fn af_strategy() -> impl Strategy<Value = AlternateFunction> {
    prop::sample::select(vec![
        AlternateFunction::Af0,
        AlternateFunction::Af1,
        AlternateFunction::Af2,
        AlternateFunction::Af3,
        AlternateFunction::Af4,
        AlternateFunction::Af5,
        AlternateFunction::Af6,
        AlternateFunction::Af7,
    ])
}

fn iwdg_prescaler_strategy() -> impl Strategy<Value = IwdgPrescaler> {
    prop::sample::select(vec![
        IwdgPrescaler::Div4,
        IwdgPrescaler::Div8,
        IwdgPrescaler::Div16,
        IwdgPrescaler::Div32,
        IwdgPrescaler::Div64,
        IwdgPrescaler::Div128,
        IwdgPrescaler::Div256,
    ])
}

fn port_base_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        any::<u32>(),
        prop::sample::select(vec![
            0,
            GPIO_BASE - 0x400,
            GPIOA_BASE,
            GPIOA_BASE + 4,
            GPIOB_BASE,
            GPIOC_BASE,
            GPIOD_BASE,
            GPIOD_BASE + 0x400,
            GPIO_END,
            u32::MAX,
        ]),
    ]
}

fn apply_update(reg: u32, clear: u32, set: u32) -> u32 {
    (reg & !clear) | set
}

fn model_swd_2bit(port: u32) -> u32 {
    match port {
        GPIOA_BASE => (0b11 << 26) | (0b11 << 28),
        GPIOB_BASE | GPIOD_BASE => 0b11 << 10,
        _ => 0,
    }
}

fn model_swd_1bit(port: u32) -> u32 {
    match port {
        GPIOA_BASE => (1 << 13) | (1 << 14),
        GPIOB_BASE | GPIOD_BASE => 1 << 5,
        _ => 0,
    }
}

fn model_swd_afrl(port: u32) -> u32 {
    match port {
        GPIOB_BASE | GPIOD_BASE => 0b1111 << 20,
        _ => 0,
    }
}

fn model_swd_afrh(port: u32) -> u32 {
    match port {
        GPIOA_BASE => (0b1111 << 20) | (0b1111 << 24),
        _ => 0,
    }
}

fn model_valid_port(port: u32) -> bool {
    matches!(port, GPIOA_BASE | GPIOB_BASE | GPIOC_BASE | GPIOD_BASE)
}

proptest! {
    #[test]
    fn gpio_pin_encodings_match_shift_model_and_are_disjoint(
        p_idx in 0..16u8,
        q_idx in 0..16u8,
        mode in pin_mode_strategy(),
        pull in pull_strategy(),
        otype in output_type_strategy(),
        speed in output_speed_strategy(),
        af in af_strategy(),
    ) {
        let p = GpioPin::new(p_idx);
        let q = GpioPin::new(q_idx);
        let shift2 = u32::from(p_idx) * 2;
        let shift4 = u32::from(p_idx % 8) * 4;

        prop_assert_eq!(p.index(), p_idx);
        prop_assert_eq!(p.bit(), 1u32 << p_idx);
        prop_assert_eq!(p.mode_mask(), 0b11u32 << shift2);
        prop_assert_eq!(p.afr_mask(), 0b1111u32 << shift4);

        let mode_bits = u32::from(mode as u8);
        let pull_bits = u32::from(pull as u8);
        let speed_bits = u32::from(speed as u8);
        let otype_bits = u32::from(otype as u8);
        let af_bits = u32::from(af as u8);

        prop_assert_eq!(p.mode(mode), mode_bits << shift2);
        prop_assert_eq!(p.mode_alternate_function(), p.mode(PinMode::AlternateFunction));
        prop_assert_eq!(p.pull(pull), pull_bits << shift2);
        prop_assert_eq!(p.speed(speed), speed_bits << shift2);
        prop_assert_eq!(p.otype(otype), otype_bits << p_idx);
        prop_assert_eq!(p.afr(af), af_bits << shift4);

        // Encodings never spill outside their field masks.
        prop_assert_eq!(p.mode(mode) & !p.mode_mask(), 0);
        prop_assert_eq!(p.pull(pull) & !p.mode_mask(), 0);
        prop_assert_eq!(p.speed(speed) & !p.mode_mask(), 0);
        prop_assert_eq!(p.otype(otype) & !p.bit(), 0);
        prop_assert_eq!(p.afr(af) & !p.afr_mask(), 0);

        if p_idx != q_idx {
            prop_assert_eq!(p.bit() & q.bit(), 0);
            prop_assert_eq!(p.mode_mask() & q.mode_mask(), 0);
            if (p_idx < 8) == (q_idx < 8) {
                prop_assert_eq!(p.afr_mask() & q.afr_mask(), 0);
            }
        }
    }

    #[test]
    fn gpio_address_and_register_decode_match_stride_model(
        addr in prop_oneof![
            any::<u32>(),
            GPIO_BASE..(GPIO_END + 0x400),
        ],
    ) {
        let decoded = GpioAddress::from_addr(addr);
        let expected_port = match addr & !0x3ff {
            GPIOA_BASE => Some(GpioPort::A),
            GPIOB_BASE => Some(GpioPort::B),
            GPIOC_BASE => Some(GpioPort::C),
            GPIOD_BASE => Some(GpioPort::D),
            _ => None,
        };
        prop_assert_eq!(GpioPort::from_addr(addr), expected_port);
        prop_assert_eq!(decoded.port, expected_port);
        if let Some(port) = expected_port {
            prop_assert_eq!(GpioPort::from_base(port.base()), Some(port));
            prop_assert_eq!(GpioPort::from_addr(port.base() + (addr & 0x3ff)), Some(port));
        }
        let offset = addr & 0x3ff;
        let expected_reg = match offset {
            GPIO_MODER => Some(GpioRegister::Moder),
            GPIO_OTYPER => Some(GpioRegister::Otyper),
            GPIO_OSPEEDR => Some(GpioRegister::Ospeedr),
            GPIO_PUPDR => Some(GpioRegister::Pupdr),
            GPIO_IDR => Some(GpioRegister::Idr),
            GPIO_ODR => Some(GpioRegister::Odr),
            GPIO_BSRR => Some(GpioRegister::Bsrr),
            GPIO_LCKR => Some(GpioRegister::Lckr),
            GPIO_AFRL => Some(GpioRegister::AfrL),
            GPIO_AFRH => Some(GpioRegister::AfrH),
            GPIO_BRR => Some(GpioRegister::Brr),
            _ => None,
        };
        prop_assert_eq!(decoded.register, expected_reg);
        if let Some(reg) = expected_reg {
            prop_assert_eq!(reg.to_string(), reg.name());
            let is_data = matches!(
                reg,
                GpioRegister::Idr | GpioRegister::Odr | GpioRegister::Bsrr | GpioRegister::Brr
            );
            prop_assert_eq!(reg.is_configuration(), !is_data);
        }
    }

    #[test]
    fn swd_guards_match_independent_policy_model(
        port in port_base_strategy(),
        clear in any::<u32>(),
        set in any::<u32>(),
        bsrr in any::<u32>(),
    ) {
        let valid = model_valid_port(port);
        prop_assert_eq!(is_valid_gpio_port(port), valid);
        prop_assert_eq!(swd_2bit_mask(port), model_swd_2bit(port));
        prop_assert_eq!(swd_1bit_mask(port), model_swd_1bit(port));
        prop_assert_eq!(swd_afrl_mask(port), model_swd_afrl(port));
        prop_assert_eq!(swd_afrh_mask(port), model_swd_afrh(port));

        prop_assert_eq!(
            is_swd_safe_2bit(port, clear, set),
            valid && ((clear | set) & model_swd_2bit(port)) == 0
        );
        prop_assert_eq!(
            is_swd_safe_1bit(port, clear, set),
            valid && ((clear | set) & model_swd_1bit(port)) == 0
        );
        prop_assert_eq!(
            is_swd_safe_afrl(port, clear, set),
            valid && ((clear | set) & model_swd_afrl(port)) == 0
        );
        prop_assert_eq!(
            is_swd_safe_afrh(port, clear, set),
            valid && ((clear | set) & model_swd_afrh(port)) == 0
        );
        prop_assert_eq!(
            is_swd_safe_bsrr(port, bsrr),
            is_swd_safe_1bit(port, bsrr & 0xffff, bsrr >> 16)
        );
    }

    #[test]
    fn register_update_enforces_containment_and_commutes(
        c1 in any::<u32>(),
        s1_raw in any::<u32>(),
        c2 in any::<u32>(),
        s2_raw in any::<u32>(),
        reg in any::<u32>(),
    ) {
        let maybe_u1 = RegisterUpdate::try_new(c1, s1_raw);
        prop_assert_eq!(maybe_u1.is_some(), s1_raw & !c1 == 0);
        if let Some(u1) = maybe_u1 {
            prop_assert_eq!((u1.clear(), u1.set()), (c1, s1_raw));
            prop_assert_eq!(u1.is_empty(), c1 == 0 && s1_raw == 0);
            prop_assert_eq!(
                u1.try_merge(c2, s2_raw).is_some(),
                s2_raw & !c2 == 0 && c1 & c2 == 0
            );
        }

        let s1 = s1_raw & c1;
        let s2 = s2_raw & c2;
        let u1 = RegisterUpdate::new(c1, s1);
        let u2 = RegisterUpdate::new(c2, s2);
        if c1 & c2 == 0 {
            let m12 = u1.try_merge(c2, s2).unwrap();
            let m21 = u2.try_merge(c1, s1).unwrap();
            prop_assert_eq!(m12, m21);
            prop_assert_eq!(
                apply_update(reg, m12.clear(), m12.set()),
                apply_update(apply_update(reg, c1, s1), c2, s2)
            );
        } else {
            prop_assert_eq!(u1.try_merge(c2, s2), None);
        }
    }

    #[test]
    fn reset_cause_matches_precedence_model(csr in any::<u32>()) {
        let cause = ResetCause::from_csr(csr);
        let expected = if csr & rcc::CSR_IWDGRSTF != 0 {
            ResetCause::Watchdog
        } else if csr & rcc::CSR_WWDGRSTF != 0 {
            ResetCause::WindowWatchdog
        } else if csr & rcc::CSR_SFTRSTF != 0 {
            ResetCause::Software
        } else if csr & rcc::CSR_LPWRRSTF != 0 {
            ResetCause::LowPower
        } else {
            ResetCause::Cold
        };
        prop_assert_eq!(cause, expected);
        prop_assert_eq!(cause.is_watchdog(), cause == ResetCause::Watchdog);
        prop_assert_eq!(cause.is_soft_reset(), cause == ResetCause::Software);
        prop_assert_eq!(cause.is_warm(), cause.is_watchdog() || cause.is_soft_reset());
        prop_assert!(!(cause.is_watchdog() && cause.is_soft_reset()));
    }

    #[test]
    fn hsi_trim_matches_non_overlapping_halfword_model(trim in any::<u32>()) {
        let lo = trim & 0xffff;
        let hi = trim >> 16;
        let expected = (lo & 0x7ff) != 0 && (lo & hi) == 0;
        prop_assert_eq!(rcc::has_non_overlapping_hsi_trim(trim), expected);
        // Exact complement with non-zero low 11 bits must always pass.
        let comp = lo | ((!lo & 0xffff) << 16);
        prop_assert_eq!(rcc::has_non_overlapping_hsi_trim(comp), (lo & 0x7ff) != 0);
    }

    #[test]
    fn iwdg_prescaler_and_reload_match_bounds_model(
        prescaler in iwdg_prescaler_strategy(),
        ticks in any::<u16>(),
    ) {
        let raw = prescaler.raw();
        prop_assert_eq!(raw, u32::from(prescaler as u8));
        prop_assert!(raw <= 6);

        let expected = (ticks <= iwdg::MAX_RELOAD).then_some(u32::from(ticks));
        prop_assert_eq!(IwdgReload::try_new(ticks).map(IwdgReload::raw), expected);
    }

    #[test]
    fn baud_divider_matches_u128_rounding_model(
        pclk in prop_oneof![any::<u32>(), Just(32_000_000u32), Just(16_000_000u32)],
        baud in prop_oneof![any::<u32>(), Just(0u32), Just(9_600u32), Just(115_200u32), Just(2_000_000u32)],
    ) {
        let expected = if baud == 0 {
            None
        } else {
            let p = u128::from(pclk);
            let b = u128::from(baud);
            let rounded = (p + (b / 2)) / b;
            if (u128::from(BaudDivider::MIN)..=u128::from(u16::MAX)).contains(&rounded) {
                u32::try_from(rounded).ok()
            } else {
                None
            }
        };
        let actual = BaudDivider::try_from_pclk(pclk, baud).map(BaudDivider::raw);
        prop_assert_eq!(actual, expected);
        if let Some(div) = actual {
            prop_assert!((u32::from(BaudDivider::MIN)..=u32::from(u16::MAX)).contains(&div));
        }
    }

    #[test]
    fn systick_reload_matches_exact_division_model(
        sysclk in prop_oneof![any::<u32>(), Just(32_000_000u32)],
        tick in prop_oneof![any::<u32>(), Just(0u32), Just(1u32), Just(1_000u32), Just(32_000_000u32)],
    ) {
        let expected = if tick == 0 || !sysclk.is_multiple_of(tick) {
            None
        } else {
            let ticks = sysclk / tick;
            if ticks >= 2 && ticks - 1 <= SysTickReload::MAX {
                Some(ticks - 1)
            } else {
                None
            }
        };
        let actual = SysTickReload::try_from_hz(sysclk, tick).map(SysTickReload::raw);
        prop_assert_eq!(actual, expected);
        if let Some(r) = actual {
            prop_assert!((1..=SysTickReload::MAX).contains(&r));
            prop_assert_eq!((r + 1).checked_mul(tick), Some(sysclk));
        }
    }

    #[test]
    fn systick_reload_accepts_all_exact_in_range_multiples(
        (ticks, tick_hz) in (2..=(SysTickReload::MAX + 1))
            .prop_flat_map(|ticks| (Just(ticks), 1..=(u32::MAX / ticks))),
    ) {
        let sysclk_hz = ticks * tick_hz;
        let reload = SysTickReload::try_from_hz(sysclk_hz, tick_hz)
            .expect("exact in-range multiple must be accepted");
        prop_assert_eq!(reload.raw(), ticks - 1);
        prop_assert_eq!(SysTickReload::from_hz(sysclk_hz, tick_hz), reload);
    }

    #[test]
    fn tim1_duty_curves_are_bounded_monotone_and_saturating(
        d1 in any::<u16>(),
        d2 in any::<u16>(),
    ) {
        let c1_full = tim1::duty_to_ccr2_full_range(d1);
        let c2_full = tim1::duty_to_ccr2_full_range(d2);
        let clamped1 = u32::from(d1.min(100));
        prop_assert_eq!(c1_full, tim1::FULL_PERIOD_TICKS - clamped1 * 100);
        prop_assert!(c1_full <= tim1::FULL_PERIOD_TICKS);
        if d1 >= 100 {
            prop_assert_eq!(c1_full, 0);
        }

        let c1_leg = tim1::duty_to_ccr2(d1);
        let c2_leg = tim1::duty_to_ccr2(d2);
        prop_assert_eq!(c1_leg, tim1::PERIOD_100HZ - clamped1 * 99);
        prop_assert!((99..=tim1::PERIOD_100HZ).contains(&c1_leg));
        if d1 >= 100 {
            prop_assert_eq!(c1_leg, 99);
        }

        if d1 <= d2 {
            prop_assert!(c1_full >= c2_full);
            prop_assert!(c1_leg >= c2_leg);
        }
    }
}
