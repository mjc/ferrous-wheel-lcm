use super::*;

#[test]
fn gpio_pin_builders_match_register_layout() {
    let pc3 = GpioPin::new(3);
    assert_eq!(pc3.bit(), 0x0008);
    assert_eq!(pc3.mode_mask(), 0x00c0);
    assert_eq!(pc3.mode(PinMode::Input), 0x0000);
    assert_eq!(pc3.mode(PinMode::Output), 0x0040);
    assert_eq!(pc3.mode(PinMode::AlternateFunction), 0x0080);
    assert_eq!(pc3.mode(PinMode::Analog), 0x00c0);
    assert_eq!(pc3.pull(Pull::None), 0x0000);
    assert_eq!(pc3.pull(Pull::Up), 0x0040);
    assert_eq!(pc3.pull(Pull::Down), 0x0080);
    assert_eq!(pc3.speed(OutputSpeed::Low), 0x0000);
    assert_eq!(pc3.speed(OutputSpeed::Medium), 0x0040);
    assert_eq!(pc3.speed(OutputSpeed::High), 0x00c0);

    let pd6 = GpioPin::new(6);
    assert_eq!(pd6.otype(OutputType::PushPull), 0);
    assert_eq!(pd6.otype(OutputType::OpenDrain), 0x40);
    assert_eq!(pd6.afr_mask(), 0x0f00_0000);
    assert_eq!(pd6.afr(AlternateFunction::Af1), 0x0100_0000);

    let pa13 = GpioPin::new(13);
    assert_eq!(pa13.afr_mask(), 0x00f0_0000);
    assert_eq!(pa13.afr(AlternateFunction::Af7), 0x0070_0000);
}

#[test]
fn board_init_masks_match_expected_values() {
    let (pc3, pc4, pc5, pc6, pc7) = (
        GpioPin::new(3),
        GpioPin::new(4),
        GpioPin::new(5),
        GpioPin::new(6),
        GpioPin::new(7),
    );
    let c_clear =
        pc3.mode_mask() | pc4.mode_mask() | pc5.mode_mask() | pc6.mode_mask() | pc7.mode_mask();
    let c_set = pc3.mode(PinMode::Input)
        | pc4.mode(PinMode::Analog)
        | pc5.mode(PinMode::Output)
        | pc6.mode(PinMode::Output)
        | pc7.mode(PinMode::Output);
    assert_eq!((c_clear, c_set), (0xffc0, 0x5700));
    assert_eq!(pc5.bit() | pc6.bit() | pc7.bit(), 0xe0);

    let (pd1, pd2, pd3, pd4, pd6) = (
        GpioPin::new(1),
        GpioPin::new(2),
        GpioPin::new(3),
        GpioPin::new(4),
        GpioPin::new(6),
    );
    assert_eq!(
        pd1.afr_mask() | pd2.afr_mask() | pd3.afr_mask() | pd6.afr_mask(),
        0x0f00_fff0
    );
    assert_eq!(
        pd1.afr(AlternateFunction::Af1)
            | pd2.afr(AlternateFunction::Af7)
            | pd3.afr(AlternateFunction::Af7)
            | pd6.afr(AlternateFunction::Af1),
        0x0100_7710
    );
    assert_eq!(pd1.bit() | pd6.bit(), 0x42);
    assert_eq!(
        pd1.otype(OutputType::PushPull) | pd6.otype(OutputType::OpenDrain),
        0x40
    );
    assert_eq!(
        (pd4.mode_mask(), pd4.speed(OutputSpeed::Medium)),
        (0x0300, 0x0100)
    );
    assert_eq!(
        pd1.mode_mask() | pd2.mode_mask() | pd3.mode_mask() | pd4.mode_mask() | pd6.mode_mask(),
        0x33fc
    );
    assert_eq!(
        pd1.mode(PinMode::AlternateFunction)
            | pd2.mode(PinMode::Analog)
            | pd3.mode(PinMode::Analog)
            | pd4.mode(PinMode::Output)
            | pd6.mode(PinMode::AlternateFunction),
        0x21f8
    );
}

#[test]
fn register_bit_constants_match_datasheet() {
    assert_eq!(flash::FLASH_ACR_LATENCY_MASK, 0x7);
    assert_eq!(flash::FLASH_ACR_LATENCY_2WS, 2);
    assert_eq!(rcc::CR_HSITRIM_MASK, 0x3ff8);
    assert_eq!(rcc::FLASH_CLK_DIV_MASK, 0x7800);
    assert_eq!(rcc::FLASH_CLK_DIV_8, 7 << 11);
    assert_eq!(rcc::CFGR_HSI_PRESCALER_MASK, 0x7f3);
    assert_eq!(rcc::CFGR3_USART1SW_MASK, 0x3);
    assert_eq!(tim1::CCMR1_OC2M_PWM2, 0x7000);
    assert_eq!(tim1::CR2_OIS2_SET, 0x0400);
    assert_eq!(tim1::CCER_CH2_ACTIVE_LOW, 0x00f0);
    assert_eq!(tim1::BDTR_MOE, 0x8000);
    assert_eq!(tim1::EGR_UG, 1);
    assert_eq!(tim1::CR1_CEN, 1);
}

#[test]
fn swd_guards_reject_protected_pins_and_allow_all_others() {
    for port in [GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE] {
        assert!(is_valid_gpio_port(port));
        for pin_idx in 0..16 {
            let pin = GpioPin::new(pin_idx);
            let is_swd = matches!(
                (port, pin_idx),
                (GPIOB_BASE | GPIOD_BASE, 5) | (GPIOA_BASE, 13 | 14)
            );
            assert_eq!(is_swd_safe_2bit(port, pin.mode_mask(), 0), !is_swd);
            assert_eq!(
                is_swd_safe_2bit(port, 0, pin.mode(PinMode::Output)),
                !is_swd
            );
            assert_eq!(is_swd_safe_1bit(port, pin.bit(), 0), !is_swd);
            assert_eq!(is_swd_safe_1bit(port, 0, pin.bit()), !is_swd);
            if pin_idx < 8 {
                assert_eq!(is_swd_safe_afrl(port, pin.afr_mask(), 0), !is_swd);
                assert_eq!(
                    is_swd_safe_afrl(port, 0, pin.afr(AlternateFunction::Af1)),
                    !is_swd
                );
            } else {
                assert_eq!(is_swd_safe_afrh(port, pin.afr_mask(), 0), !is_swd);
                assert_eq!(
                    is_swd_safe_afrh(port, 0, pin.afr(AlternateFunction::Af1)),
                    !is_swd
                );
            }
        }
    }
    assert!(!is_valid_gpio_port(GPIO_END));
}

#[test]
fn reset_cause_and_clock_flags_decode_cleanly() {
    assert_eq!(ResetCause::from_csr(0), ResetCause::Cold);
    assert!(!ResetCause::Cold.is_warm());
    assert!(!ResetCause::Cold.is_watchdog());

    assert_eq!(ResetCause::from_csr(rcc::CSR_SFTRSTF), ResetCause::Software);
    assert!(ResetCause::Software.is_warm());
    assert!(!ResetCause::Software.is_watchdog());

    assert_eq!(
        ResetCause::from_csr(rcc::CSR_IWDGRSTF | rcc::CSR_SFTRSTF),
        ResetCause::Watchdog
    );
    assert!(ResetCause::Watchdog.is_warm());
    assert!(ResetCause::Watchdog.is_watchdog());

    assert_eq!(
        (AhbClocks::GPIOA | AhbClocks::GPIOB | AhbClocks::GPIOC | AhbClocks::GPIOD).bits(),
        rcc::AHBENR_GPIOA_TO_D
    );
    assert_eq!(
        (Apb2Clocks::ADC1 | Apb2Clocks::TIM1 | Apb2Clocks::USART1).bits(),
        rcc::APB2ENR_ADC1 | rcc::APB2ENR_TIM1 | rcc::APB2ENR_USART1
    );
}

#[test]
fn validated_peripheral_configs_match_hardware_equations() {
    assert_eq!(IwdgPrescaler::Div256.raw(), iwdg::PR_DIV256);
    assert_eq!(IwdgReload::new(1335).raw(), 1335);
    assert_eq!(IwdgReload::try_new(0x0fff).map(IwdgReload::raw), Some(4095));
    assert_eq!(IwdgReload::try_new(0x1000), None);

    assert_eq!(BaudDivider::from_pclk(32_000_000, 115_200).raw(), 278);
    assert_eq!(BaudDivider::try_from_pclk(32_000_000, 0), None);
    assert_eq!(BaudDivider::try_from_pclk(32_000_000, 3_000_000), None);
    assert_eq!(BaudDivider::try_from_pclk(32_000_000, 100), None);

    assert_eq!(SysTickReload::from_hz(32_000_000, 1_000).raw(), 31_999);
    assert_eq!(SysTickReload::try_from_hz(32_000_000, 0), None);
    assert_eq!(SysTickReload::try_from_hz(32_000_000, 32_000_000), None);
    assert_eq!(SysTickReload::try_from_hz(32_000_000, 1), None);

    assert_eq!(tim1::duty_to_ccr2(0), 9999);
    assert_eq!(tim1::duty_to_ccr2(1), 9900);
    assert_eq!(tim1::duty_to_ccr2(50), 5049);
    assert_eq!(tim1::duty_to_ccr2(100), 99);
    assert_eq!(tim1::duty_to_ccr2(250), 99);
}
