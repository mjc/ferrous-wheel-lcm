use super::*;

struct RenderCase {
    soc: Option<u8>,
    charge_state: super::super::charge::ChargeState,
    mode: IdleMode,
    active_slot: Option<SettingSlot>,
    flags: u8,
    phase: u8,
}

fn render_production_bar(
    telemetry: &Telemetry,
    prefs: &Preferences,
    case: RenderCase,
) -> [[u8; 3]; BAR_PIXELS] {
    let mut lighting = super::super::lighting::Lighting::new();
    lighting.observe_sample(telemetry, None);
    if let Some(soc) = case.soc {
        lighting.observe_battery(Percent::try_new(soc).unwrap());
    }
    let display = telemetry.display_sample();
    let mut p = Mock::default();
    lighting.render_pixels(
        &mut p,
        &super::super::lighting::LightingInput {
            telemetry: Some(&display),
            prefs,
            mode: case.mode,
            active_slot: case.active_slot,
            charge_state: case.charge_state,
            flags: case.flags,
            phase: case.phase,
            dt_ms: 4,
        },
    );
    p.pixels
}

fn handtest_frame(pads: FootpadState) -> [u8; 24] {
    let mut payload = [0u8; 12];
    payload[0] = 36;
    payload[1] = 101;
    payload[2] = 24;
    payload[3] =
        (lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f) | ((pads.id() & 0x03) << 4) | 0x80;
    payload[4] = 3;
    payload[10..12].copy_from_slice(&600i16.to_be_bytes());
    frame(&payload)
}

#[test]
fn lock_indicator_beats_footpads_and_status_leds_off() {
    let mut prefs = Preferences::defaults();
    prefs.set_flag(Preferences::FLAG_STATUS_LEDS, false);
    let mut telemetry = safe_telemetry();
    telemetry.source = Source::Refloat {
        state: lcm_core::RefloatState::Disabled,
        handtest: false,
        brightness: None,
    };
    telemetry.pads = FootpadState::Left;

    let pixels = render_production_bar(
        &telemetry,
        &prefs,
        RenderCase {
            soc: None,
            charge_state: super::super::charge::ChargeState::None,
            mode: IdleMode::Parked,
            active_slot: None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 0,
        },
    );
    let mut expected = [[0; 3]; BAR_PIXELS];
    Animator::new().render_effect(Effect::Breathe, 0, 96, &mut expected);
    assert_eq!(pixels, expected, "Lock must beat footpads and status-off");
}

#[test]
fn critical_battery_is_visible_when_parked_and_charging_takes_priority() {
    let prefs = Preferences::defaults();
    let telemetry = safe_telemetry();
    let phase = 64;
    let critical = render_production_bar(
        &telemetry,
        &prefs,
        RenderCase {
            soc: Some(3),
            charge_state: super::super::charge::ChargeState::None,
            mode: IdleMode::Parked,
            active_slot: None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase,
        },
    );
    assert!(
        critical
            .iter()
            .all(|pixel| pixel[0] > 0 && pixel[1..] == [0, 0])
    );

    let charging = render_production_bar(
        &telemetry,
        &prefs,
        RenderCase {
            soc: Some(3),
            charge_state: super::super::charge::ChargeState::Charging,
            mode: IdleMode::Parked,
            active_slot: None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase,
        },
    );
    let pulse = lcm_core::anim::pulse_half(128, phase);
    let mut expected = [[0; 3]; BAR_PIXELS];
    expected[0] = [pulse, 0, 0];
    assert_eq!(
        charging, expected,
        "charging progress must beat critical pulse"
    );
}

#[test]
fn fault_handtest_and_menu_overlay_precedence_is_preserved() {
    use super::super::charge::ChargeState;

    let prefs = Preferences::defaults();
    let mut fault = safe_telemetry();
    fault.fault = Some(NonZeroU8::new(3).unwrap());

    let fault_pixels = render_production_bar(
        &fault,
        &prefs,
        RenderCase {
            soc: Some(50),
            charge_state: ChargeState::Charging,
            mode: IdleMode::Parked,
            active_slot: None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 0,
        },
    );
    let mut expected_fault = [[0; 3]; BAR_PIXELS];
    expected_fault[..3].fill([255, 0, 0]);
    assert_eq!(fault_pixels, expected_fault, "Fault must beat Charging");

    let mut handtest = fault;
    handtest.source = Source::Refloat {
        state: lcm_core::RefloatState::FaultStartup,
        handtest: true,
        brightness: None,
    };
    handtest.pads = FootpadState::Left;
    let handtest_pixels = render_production_bar(
        &handtest,
        &prefs,
        RenderCase {
            soc: None,
            charge_state: ChargeState::None,
            mode: IdleMode::Parked,
            active_slot: None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 12,
        },
    );
    let mut expected_handtest = [[0; 3]; BAR_PIXELS];
    Animator::new().render_handtest_idle(FootpadState::Left, 12, 128, &mut expected_handtest);
    assert_eq!(
        handtest_pixels, expected_handtest,
        "Handtest must beat Fault"
    );

    let menu_pixels = render_production_bar(
        &handtest,
        &prefs,
        RenderCase {
            soc: None,
            charge_state: ChargeState::None,
            mode: IdleMode::Active,
            active_slot: Some(SettingSlot::DutyAlarm),
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 2,
        },
    );
    assert_eq!(&menu_pixels[..7], &[[255, 0, 0]; 7]);
    assert_eq!(&menu_pixels[7..], &[[0; 3]; BAR_PIXELS - 7]);

    let shutdown_pixels = render_production_bar(
        &handtest,
        &prefs,
        RenderCase {
            soc: None,
            charge_state: ChargeState::None,
            mode: IdleMode::ShuttingDown,
            active_slot: Some(SettingSlot::DutyAlarm),
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 0,
        },
    );
    assert_eq!(shutdown_pixels, [[255, 0, 0]; BAR_PIXELS]);
    let menu_returns = render_production_bar(
        &handtest,
        &prefs,
        RenderCase {
            soc: None,
            charge_state: ChargeState::None,
            mode: IdleMode::ShuttingDown,
            active_slot: Some(SettingSlot::DutyAlarm),
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 16,
        },
    );
    assert_eq!(&menu_returns[..7], &[[255, 0, 0]; 7]);
    assert_eq!(&menu_returns[7..], &[[0; 3]; BAR_PIXELS - 7]);
}

#[test]
fn status_leds_off_is_dark_but_footpads_still_render() {
    let mut prefs = Preferences::defaults();
    prefs.set_flag(Preferences::FLAG_STATUS_LEDS, false);
    let mut telemetry = safe_telemetry();

    assert_eq!(
        render_production_bar(
            &telemetry,
            &prefs,
            RenderCase {
                soc: None,
                charge_state: super::super::charge::ChargeState::None,
                mode: IdleMode::Parked,
                active_slot: None,
                flags: super::super::lighting::LIGHT_SAFE,
                phase: 0,
            },
        ),
        [[0; 3]; BAR_PIXELS]
    );

    telemetry.pads = FootpadState::Left;
    let pads = render_production_bar(
        &telemetry,
        &prefs,
        RenderCase {
            soc: None,
            charge_state: super::super::charge::ChargeState::None,
            mode: IdleMode::Parked,
            active_slot: None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 0,
        },
    );
    assert!(pads.iter().any(|pixel| *pixel != [0; 3]));
}

#[test]
fn overlay_does_not_stop_the_hidden_animation_from_advancing() {
    let mut prefs = Preferences::defaults();
    prefs.set_animation(AnimSlot::Ride, Effect::Rainbow);
    let mut telemetry = safe_telemetry();
    telemetry.fault = Some(NonZeroU8::new(2).unwrap());
    let mut lighting = super::super::lighting::Lighting::new();
    lighting.observe_sample(&telemetry, None);
    let mut p = Mock::default();
    let fault_display = telemetry.display_sample();
    for _ in 0..2 {
        lighting.render_pixels(
            &mut p,
            &super::super::lighting::LightingInput {
                telemetry: Some(&fault_display),
                prefs: &prefs,
                mode: IdleMode::Parked,
                active_slot: None,
                charge_state: super::super::charge::ChargeState::None,
                flags: super::super::lighting::LIGHT_ADVANCE_ANIM,
                phase: 0,
                dt_ms: 4,
            },
        );
    }
    telemetry.fault = None;
    lighting.observe_sample(&telemetry, None);
    let display = telemetry.display_sample();
    lighting.render_pixels(
        &mut p,
        &super::super::lighting::LightingInput {
            telemetry: Some(&display),
            prefs: &prefs,
            mode: IdleMode::Parked,
            active_slot: None,
            charge_state: super::super::charge::ChargeState::None,
            flags: super::super::lighting::LIGHT_ADVANCE_ANIM,
            phase: 0,
            dt_ms: 4,
        },
    );

    let mut expected = [[0; 3]; BAR_PIXELS];
    let mut animator = Animator::new();
    let intensity = lcm_core::anim::scale_pct_to_u8(prefs.status_brightness);
    for _ in 0..3 {
        animator.render_effect_paced(Effect::Rainbow, 0, intensity, true, &mut expected);
    }
    assert_eq!(p.pixels, expected);
}

#[test]
fn handtest_closes_an_open_menu_and_keeps_its_overlay() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store.prefs = Preferences::defaults();
    flush_debounce(&mut app, &mut p);
    click_sequence(&mut app, &mut p, 4);
    assert!(app.menu.is_active());

    p.reply = Some(handtest_frame(FootpadState::Right));
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    assert!(!app.menu.is_active());
    assert!(p.pixels.iter().any(|pixel| *pixel != [0; 3]));
}

#[test]
fn preview_and_output_paths_drive_buzzer_led_and_refloat_charging_display() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::Charging,
            FootpadState::None,
            0,
            600,
            None,
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store
        .prefs
        .set_flag(Preferences::FLAG_STATUS_LEDS, true);
    app.buzzer.step_10ms(BuzzerInput {
        duty_alert_pct: app.store.prefs.duty_alert_pct,
        trigger: Some(ToneId::MuteOn),
        ..BuzzerInput::default()
    });
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(p.pixels.iter().any(|pixel| *pixel != [0; 3]));
    assert!(p.buzz_seen);
    assert!(p.led);
    assert_eq!(p.delay, crate::power::IDLE_TICK_MS);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn refloat_telemetry_updates_remote_brightness_baseline(
        brightness in arb_brightness(),
        changed in arb_brightness(),
        saved in 0u8..=100,
        safe in any::<bool>(),
    ) {
        let mut p = Mock {
            reply: Some(refloat_frame(
                lcm_core::RefloatState::FaultStartup,
                FootpadState::None,
                0,
                600,
                Some(brightness),
                &[],
            )),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
        let saved_pct = Percent::try_new(saved).unwrap();
        let saved_st = Percent::try_new(20).unwrap();
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        // First observation records baseline without populating active overrides.
        prop_assert_eq!(app.lighting.effective_headlight(saved_pct, safe), saved_pct);
        prop_assert_eq!(app.lighting.effective_status(saved_st), saved_st);

        // Local override holds while remote baseline repeats, and clears on any remote change.
        let local = saved_pct;
        app.lighting.set_local_headlight(local);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        prop_assert_eq!(app.lighting.effective_headlight(Percent::MAX, safe), local);
        prop_assert_eq!(app.lighting.effective_status(saved_st), saved_st);

        p.reply = Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            600,
            Some(changed),
            &[],
        ));
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        let expected_riding = if changed.riding() != brightness.riding() {
            changed.riding()
        } else {
            local
        };
        let expected_idle = if changed.idle() != brightness.idle() {
            changed.idle()
        } else {
            local
        };
        let expected_status = if changed.status() != brightness.status() {
            changed.status()
        } else {
            saved_st
        };
        prop_assert_eq!(
            app.lighting.effective_headlight(Percent::MAX, safe),
            if safe { expected_idle } else { expected_riding }
        );
        prop_assert_eq!(app.lighting.effective_status(saved_st), expected_status);
    }
}
#[test]
fn framed_imu_suppresses_lifted_light_tracks_side_roll_and_expires_on_miss() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        battery_permille: Some(750),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let payload = vesc_protocol::telemetry::encode_imu_roll_pitch(0x3fc9_0fdb, 0x3fc9_0fdb);
    // Advance to the first IMU slot (tick 16; tick 8 is the first Battery slot).
    for _ in 0..15 {
        p.reply = Some(parked_frame());
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    p.reply = Some(frame(&payload));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(app.imu.lifted());
    assert_eq!(p.lights.signed_percent(), 92, "fader starts its 20 ms ramp");
    // Next IMU slot is tick 32 (after battery slot at tick 24); 2 samples satisfy dwell.
    for _ in 0..15 {
        p.reply = Some(parked_frame());
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    p.reply = Some(frame(&payload));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(app.imu.rolled_on_side());
    // Missed IMU polls must expire stale lifted/rolled state.
    for _ in 0..usize::from(IMU_STALE_MISSES) {
        for _ in 0..15 {
            p.reply = Some(parked_frame());
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        p.reply = None;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(!app.imu.lifted());
    assert!(!app.imu.rolled_on_side());
}

#[test]
fn status_bar_preserves_battery_footpads_and_high_duty_over_decorative_effects() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            560,
            None,
            &[],
        )),
        battery_permille: Some(550),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);

    // Ticks 1..=7: Refloat telemetry; Tick 8 (`8 & 8 != 0`): cmd 51 fetches exact VESC 55%.
    let mut parked = safe_telemetry();
    parked.decivolts = lcm_core::Decivolts::try_new(560).unwrap();
    let mut expected_battery = [[0; 3]; BAR_PIXELS];
    status_bar_with_options(
        Percent::try_new(55).unwrap(),
        &parked,
        scale_percent(app.store.prefs.status_brightness.get()),
        app.store.prefs.duty_alert_pct.get(),
        None,
        true,
        &mut expected_battery,
    );
    for _ in 0..8 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(p.pixels, expected_battery);

    // Active footpads must win over a decorative Idle/Ride animation (Rainbow).
    app.store
        .prefs
        .set_animation(AnimSlot::Idle, Effect::Rainbow);
    app.store
        .prefs
        .set_animation(AnimSlot::Ride, Effect::Rainbow);
    let mut with_pad = safe_telemetry();
    with_pad.pads = FootpadState::Left;
    let mut expected_pad = [[0; 3]; BAR_PIXELS];
    status_bar_with_options(
        Percent::try_new(55).unwrap(),
        &with_pad,
        scale_percent(app.store.prefs.status_brightness.get()),
        app.store.prefs.duty_alert_pct.get(),
        None,
        true,
        &mut expected_pad,
    );
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, expected_pad);

    // High riding duty (>= 75%) must win over Rainbow ride animation.
    let mut high_duty = safe_telemetry();
    high_duty.source = Source::Refloat {
        state: lcm_core::RefloatState::Running,
        handtest: false,
        brightness: None,
    };
    high_duty.motion = Motion::Riding {
        duty: 85,
        inverted: false,
    };
    let mut expected_duty = [[0; 3]; BAR_PIXELS];
    status_bar_with_options(
        Percent::try_new(55).unwrap(),
        &high_duty,
        scale_percent(app.store.prefs.status_brightness.get()),
        app.store.prefs.duty_alert_pct.get(),
        None,
        true,
        &mut expected_duty,
    );
    p.reply = Some(riding_frame(85));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, expected_duty);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn status_bar_uses_vesc_battery_soc_independent_of_pack_voltage(
        dv_a in 300u16..=1000u16,
        dv_b in 300u16..=1000u16,
        soc_raw in 10u8..=100u8,
        phase in any::<u8>(),
    ) {
        let prefs = Preferences::defaults();
        let soc = Percent::try_new(soc_raw).unwrap();
        let mut p_a = Mock::default();
        let mut p_b = Mock::default();
        let mut parked_a = safe_telemetry();
        parked_a.decivolts = lcm_core::Decivolts::try_new(dv_a).unwrap();
        let mut parked_b = safe_telemetry();
        parked_b.decivolts = lcm_core::Decivolts::try_new(dv_b).unwrap();

        let mut la = super::super::lighting::Lighting::new();
        la.observe_sample(&parked_a, Some(soc));
        la.render(
            &mut p_a,
            super::super::lighting::LightingInput {
                telemetry: Some(&parked_a.display_sample()),
                prefs: &prefs,
                mode: IdleMode::Active,
                active_slot: None,
                charge_state: super::super::charge::ChargeState::None,
                flags: super::super::lighting::LIGHT_SAFE,
                phase,
                dt_ms: 76,
            },
        );
        let mut lb = super::super::lighting::Lighting::new();
        lb.observe_sample(&parked_b, Some(soc));
        lb.render(
            &mut p_b,
            super::super::lighting::LightingInput {
                telemetry: Some(&parked_b.display_sample()),
                prefs: &prefs,
                mode: IdleMode::Active,
                active_slot: None,
                charge_state: super::super::charge::ChargeState::None,
                flags: super::super::lighting::LIGHT_SAFE,
                phase,
                dt_ms: 76,
            },
        );
        prop_assert_eq!(p_a.pixels, p_b.pixels);

        let mut expected = [[0; 3]; lcm_core::anim::BAR_PIXELS];
        status_bar_with_options(
            soc,
            &parked_a,
            scale_percent(prefs.status_brightness.get()),
            prefs.duty_alert_pct.get(),
            None,
            true,
            &mut expected,
        );
        prop_assert_eq!(p_a.pixels, expected);
    }
}

#[test]
fn battery_slot_updates_soc_without_clobbering_refloat_telemetry_across_tick_wrap() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        battery_permille: Some(420),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store
        .prefs
        .set_animation(AnimSlot::Ride, Effect::Battery);
    app.store
        .prefs
        .set_animation(AnimSlot::Idle, Effect::Battery);
    app.tick = 254;
    let mut rx = [0; lcm_core::MAX_FRAME];
    // Tick 255: Refloat telemetry; tick 0: IMU; ticks 1..=7: telemetry; tick 8 (`8 & 8 != 0`): cmd 51 updates SoC to 42%.
    for _ in 0..10 {
        app.step(&mut p, &mut rx);
    }
    let bar_42 = p.pixels;
    assert_ne!(bar_42, [[0; 3]; BAR_PIXELS]);
    assert_eq!(
        app.lighting.battery_soc().percent().map(Percent::get),
        Some(42)
    );

    // Corrupt/missing telemetry frames retain the last known VESC SoC cleanly.
    p.battery_permille = None;
    for reply in [None, Some(frame(&[9]))] {
        p.reply = reply;
        app.step(&mut p, &mut rx);
        assert_eq!(p.pixels, bar_42);
    }
    // Next cmd 51 slot (`tick 24`) with updated 84% refreshes the bar.
    app.tick = 23;
    p.battery_permille = Some(840);
    app.step(&mut p, &mut rx);
    assert_ne!(p.pixels, bar_42);
    assert_eq!(
        app.lighting.battery_soc().percent().map(Percent::get),
        Some(84)
    );
}

#[test]
fn invalid_battery_replies_expire_the_gauge_even_with_fresh_motion() {
    for fallback in [false, true] {
        let mut board = Mock {
            reply: (!fallback).then(parked_frame),
            battery_permille: Some(420),
            ..Mock::default()
        };
        let mut app = App::new(&mut board);
        let mut rx = [0; lcm_core::MAX_FRAME];
        for _ in 0..16 {
            app.step(&mut board, &mut rx);
            if app.lighting.battery_soc().percent().is_some() {
                break;
            }
        }
        assert_eq!(app.telemetry.in_vesc_fallback(), fallback);
        assert_eq!(
            app.lighting.battery_soc().percent().map(Percent::get),
            Some(42)
        );
        for poll in 1..=super::BATTERY_SOC_STALE_POLLS {
            board.battery_permille = Some(1001);
            if !fallback {
                board.reply = Some(parked_frame());
                // Miss a slot, return a malformed payload, then invalid percentages.
                if poll == 16 || poll == 32 {
                    board.battery_permille = None;
                    board.reply = (poll == 32).then(|| frame(&[9]));
                }
            }
            app.step(&mut board, &mut rx);
            let expected = (poll < super::BATTERY_SOC_STALE_POLLS).then_some(42);
            assert_eq!(
                app.lighting.battery_soc().percent().map(Percent::get),
                expected
            );
        }
        assert!(app.telemetry.is_fresh());
        if !fallback {
            assert_eq!(board.pixels, [[0; 3]; BAR_PIXELS]);
        }
        board.battery_permille = Some(840);
        for _ in 0..16 {
            app.step(&mut board, &mut rx);
        }
        assert_eq!(
            app.lighting.battery_soc().percent().map(Percent::get),
            Some(84)
        );
    }
}

#[test]
fn stale_battery_soc_expires_without_low_or_full_indications_and_recovers() {
    let parked = safe_telemetry();
    let mut lighting = super::super::lighting::Lighting::new();
    lighting.observe_sample(&parked, None);

    // A stale low reading must become unknown instead of keeping the low alert lit.
    lighting.observe_battery(Percent::try_new(4).unwrap());
    for _ in 0..super::BATTERY_SOC_STALE_POLLS {
        lighting.age_battery_poll();
    }
    assert_eq!(lighting.battery_soc().percent(), None);
    assert!(!lighting.battery_soc().is_full());
    assert_eq!(
        lighting.battery_soc().alert(),
        lcm_core::battery::BatteryAlert::Normal
    );

    // The same expiry must clear a stale full reading, then a fresh value restores it.
    lighting.observe_battery(Percent::try_new(99).unwrap());
    for _ in 0..super::BATTERY_SOC_STALE_POLLS {
        lighting.age_battery_poll();
    }
    assert_eq!(lighting.battery_soc().percent(), None);
    assert!(!lighting.battery_soc().is_full());
    lighting.observe_battery(Percent::try_new(100).unwrap());
    assert_eq!(
        lighting.battery_soc().percent().map(Percent::get),
        Some(100)
    );
    assert!(lighting.battery_soc().is_full());

    // A generic VESC sample refreshes the same poll-age window used in fallback.
    let mut generic = parked;
    generic.source = Source::Vesc;
    lighting.observe_sample(&generic, Some(Percent::try_new(50).unwrap()));
    for _ in 0..super::BATTERY_SOC_STALE_POLLS - 1 {
        assert!(!lighting.age_battery_poll());
    }
    assert_eq!(lighting.battery_soc().percent().map(Percent::get), Some(50));
    assert!(lighting.age_battery_poll());
    assert_eq!(lighting.battery_soc().percent(), None);
}

#[test]
fn low_battery_idle_red_flash_uses_shared_battery_alert_threshold() {
    use lcm_core::battery::{BatteryAlert, LOW_BATTERY_ALERT_PERCENT};

    let mut prefs = Preferences::defaults();
    prefs.animations = [Effect::Off; 5];
    let telemetry = safe_telemetry();
    let display = telemetry.display_sample();
    let mut p = Mock::default();

    let mut render_ticks =
        |lighting: &mut super::super::lighting::Lighting, flags: u8, dt_ms: u16, ticks: usize| {
            for _ in 0..ticks {
                lighting.render_pixels(
                    &mut p,
                    &super::super::lighting::LightingInput {
                        telemetry: Some(&display),
                        prefs: &prefs,
                        mode: IdleMode::Parked,
                        active_slot: None,
                        charge_state: super::super::charge::ChargeState::None,
                        flags,
                        phase: 0,
                        dt_ms,
                    },
                );
            }
            p.pixels
        };

    // Confirm threshold is 10% and matches BatteryAlert::Low boundaries.
    assert_eq!(LOW_BATTERY_ALERT_PERCENT, 10);

    // Just below threshold (9%): flashes solid [255, 20, 20] after 10,000 ms while parked/safe,
    // stays lit through the 50 ms pulse, then clears on wrap.
    let mut below = super::super::lighting::Lighting::new();
    below.observe_sample(&telemetry, None);
    below.observe_battery(Percent::try_new(LOW_BATTERY_ALERT_PERCENT - 1).unwrap());
    assert_eq!(below.battery_soc().alert(), BatteryAlert::Low);
    assert_eq!(
        render_ticks(&mut below, super::super::lighting::LIGHT_SAFE, 1_000, 9),
        [[0; 3]; BAR_PIXELS]
    );
    assert_eq!(
        render_ticks(&mut below, super::super::lighting::LIGHT_SAFE, 996, 1),
        [[0; 3]; BAR_PIXELS]
    );
    assert_eq!(
        render_ticks(&mut below, super::super::lighting::LIGHT_SAFE, 4, 1),
        [[255, 20, 20]; BAR_PIXELS]
    );
    assert_eq!(
        render_ticks(&mut below, super::super::lighting::LIGHT_SAFE, 46, 1),
        [[255, 20, 20]; BAR_PIXELS]
    );
    let after_pulse = render_ticks(&mut below, super::super::lighting::LIGHT_SAFE, 4, 1);
    assert_ne!(after_pulse, [[255, 20, 20]; BAR_PIXELS]);
    assert!(after_pulse.iter().all(|px| px[0] < 255));

    // Not LIGHT_SAFE (riding): low-battery idle flash never triggers (decays to dark).
    assert_eq!(
        render_ticks(&mut below, 0, 10_000, 64),
        [[0; 3]; BAR_PIXELS]
    );

    // At threshold (10%): BatteryAlert::Normal never flashes red even while parked/safe.
    let mut at_threshold = super::super::lighting::Lighting::new();
    at_threshold.observe_sample(&telemetry, None);
    at_threshold.observe_battery(Percent::try_new(LOW_BATTERY_ALERT_PERCENT).unwrap());
    assert_eq!(at_threshold.battery_soc().alert(), BatteryAlert::Normal);
    for _ in 0..4 {
        assert_eq!(
            render_ticks(
                &mut at_threshold,
                super::super::lighting::LIGHT_SAFE,
                5_000,
                1
            ),
            [[0; 3]; BAR_PIXELS]
        );
    }

    // Critical (5%): critical red pulse wins immediately instead of waiting for 10 s flash.
    let mut critical = super::super::lighting::Lighting::new();
    critical.observe_sample(&telemetry, None);
    critical.observe_battery(Percent::try_new(5).unwrap());
    assert_eq!(critical.battery_soc().alert(), BatteryAlert::Critical);
    let crit_pixels = render_ticks(&mut critical, super::super::lighting::LIGHT_SAFE, 10_000, 1);
    assert_ne!(crit_pixels, [[255, 20, 20]; BAR_PIXELS]);
    assert!(crit_pixels.iter().all(|px| px[0] > 0 && px[1..] == [0, 0]));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn expired_headlights_restart_from_dark_in_either_direction(
        negative in any::<bool>(),
        erpm_mag in 200i16..=5000i16,
        duty in 5i8..=80i8,
    ) {
        let erpm = if negative { -erpm_mag } else { erpm_mag };
        let mut p = Mock {
            reply: Some(riding_frame(duty)),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
        let mut rx = [0; lcm_core::MAX_FRAME];
        for _ in 0..14 {
            app.step(&mut p, &mut rx);
        }
        prop_assert!(p.lights.signed_percent() > 8);
        p.reply = None;
        app.step(&mut p, &mut rx);
        prop_assert_ne!(p.lights, Headlight::OFF);
        for _ in 0..24 {
            app.step(&mut p, &mut rx);
        }
        prop_assert_eq!(p.lights, Headlight::OFF);

        let flags = LcmFlags {
            state: lcm_core::RefloatState::Running,
            footpad: FootpadState::None,
            handtest: false,
        };
        let sample = LcmSample::try_new(
            flags,
            0,
            u8::try_from(duty).unwrap(),
            erpm,
            0,
            lcm_core::Decivolts::try_new(600).unwrap(),
            LcmExtension::None,
        )
        .unwrap();
        let mut reply = [0; 24];
        encode_lcm_poll_reply_frame_into(&LcmPollReply::Active(sample), &mut reply).unwrap();
        p.reply = Some(reply);
        // Wait for the Refloat reprobe after VESC fallback.
        for _ in 0..60 {
            app.step(&mut p, &mut rx);
            if app.telemetry.current().is_some() {
                break;
            }
        }
        // The 76 ms host frame advances the 20 ms fader divider three or four
        // times depending on its phase; the first visible step is 6 percent.
        prop_assert_eq!(p.lights.signed_percent(), if erpm < 0 { -6 } else { 6 });
    }

    #[test]
    fn scale_percent_is_monotone_and_bounded(a in 0u8..=100u8, b in 0u8..=100u8) {
        prop_assert_eq!(scale_percent(0), 0);
        prop_assert_eq!(scale_percent(100), 255);
        if a <= b {
            prop_assert!(scale_percent(a) <= scale_percent(b));
        } else {
            prop_assert!(scale_percent(a) >= scale_percent(b));
        }
    }

    #[test]
    fn headlight_safety_suppression_and_ramp_bounds(
        steps in prop::collection::vec(
            (
                any::<bool>(), // has_telemetry
                arb_footpad(),
                any::<bool>(), // flywheel
                any::<bool>(), // headlights_enabled
                any::<bool>(), // lifted
                any::<bool>(), // safe
                any::<bool>(), // preview_brightness
                prop::sample::select(&[IdleMode::Active, IdleMode::Parked, IdleMode::Dozing, IdleMode::ShuttingDown][..]),
            ),
            1..=30,
        ),
        prefs_base in arb_prefs(),
    ) {
        let mut p = Mock::default();
        let mut lighting = super::super::lighting::Lighting::new();
        for (has_tel, pads, flywheel, hl_on, lifted, safe, preview, mode) in steps {
            let mut prefs = prefs_base;
            prefs.set_flag(Preferences::FLAG_HEADLIGHTS, hl_on);
            let mut t = safe_telemetry();
            t.pads = pads;
            if flywheel {
                t.source = Source::Refloat {
                    state: lcm_core::RefloatState::RunningFlywheel,
                    handtest: false,
                    brightness: None,
                };
            }
            if has_tel {
                lighting.observe_sample(&t, None);
            }
            let flags = (if safe { super::super::lighting::LIGHT_SAFE } else { 0 })
                | (if lifted { super::super::lighting::LIGHT_IMU_LIFTED } else { 0 });
            lighting.update_headlights(
                &mut p,
                &super::super::lighting::LightingInput {
                    telemetry: has_tel.then_some(&t.display_sample()),
                    prefs: &prefs,
                    mode,
                    active_slot: preview.then_some(SettingSlot::Brightness),
                    charge_state: super::super::charge::ChargeState::None,
                    flags,
                    phase: 0,
                    dt_ms: 20,
                },
            );
            prop_assert!(p.lights.signed_percent().unsigned_abs() <= 100);
            if !has_tel {
                prop_assert_eq!(p.lights, Headlight::OFF);
            } else if !preview && (!hl_on || (safe && lifted) || (flywheel && pads.is_clear())) {
                for _ in 0..200 {
                    lighting.update_headlights(
                        &mut p,
                        &super::super::lighting::LightingInput {
                            telemetry: Some(&t.display_sample()),
                            prefs: &prefs,
                            mode,
                            active_slot: None,
                            charge_state: super::super::charge::ChargeState::None,
                            flags,
                            phase: 0,
                            dt_ms: 20,
                        },
                    );
                    if p.lights == Headlight::OFF {
                        break;
                    }
                }
                prop_assert_eq!(p.lights, Headlight::OFF);
            }
        }
    }
}

#[test]
fn riding_at_speed_with_engaged_footpads_renders_ride_animation() {
    let mut prefs = Preferences::defaults();
    prefs.status_brightness = Percent::MAX;
    prefs.set_animation(AnimSlot::Ride, Effect::Weld);

    let mut lighting = super::super::lighting::Lighting::new();
    let mut p = Mock::default();

    let mut riding = safe_telemetry();
    riding.source = Source::Refloat {
        state: lcm_core::RefloatState::Running,
        handtest: false,
        brightness: None,
    };
    riding.motion = Motion::Riding {
        duty: 30,
        inverted: false,
    };
    riding.pads = FootpadState::Both;
    riding.erpm = 1000;

    let mut expected_flux = [[0; 3]; BAR_PIXELS];
    #[cfg(not(feature = "mercury"))]
    Animator::new().render_effect(Effect::Weld, 0, 255, &mut expected_flux);
    #[cfg(feature = "mercury")]
    {
        let payload = vesc_protocol::telemetry::encode_imu_roll_pitch(0, 0);
        lighting
            .mercury
            .observe(lcm_core::imu::decode_imu(&payload).unwrap());
        expected_flux.fill([0, 0, 31]);
        expected_flux[4..6].fill([255; 3]);
    }

    lighting.observe_battery(Percent::try_new(80).unwrap());
    lighting.observe_sample(&riding, None);
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            telemetry: Some(&riding.display_sample()),
            prefs: &prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::super::charge::ChargeState::None,
            flags: 0,
            phase: 0,
            dt_ms: 25,
        },
    );
    assert_eq!(
        p.pixels, expected_flux,
        "faded-out footpads (|erpm| >= 475) must not hide AnimSlot::Ride"
    );

    // Slow riding (|erpm| <= 250) still keeps visible footpad feedback over Ride.
    riding.erpm = 200;
    let mut expected_pads = [[0; 3]; BAR_PIXELS];
    status_bar_with_options(
        Percent::try_new(80).unwrap(),
        &riding,
        255,
        prefs.duty_alert_pct.get(),
        None,
        true,
        &mut expected_pads,
    );
    lighting.observe_sample(&riding, None);
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            telemetry: Some(&riding.display_sample()),
            prefs: &prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::super::charge::ChargeState::None,
            flags: 0,
            phase: 1,
            dt_ms: 25,
        },
    );
    assert_eq!(
        p.pixels, expected_pads,
        "visible footpads (|erpm| <= 250) must still override AnimSlot::Ride"
    );

    // High duty (>= 70%) still overrides Ride even above 475 ERPM.
    riding.erpm = 1000;
    riding.motion = Motion::Riding {
        duty: 85,
        inverted: false,
    };
    let mut expected_duty = [[0; 3]; BAR_PIXELS];
    status_bar_with_options(
        Percent::try_new(80).unwrap(),
        &riding,
        255,
        prefs.duty_alert_pct.get(),
        None,
        true,
        &mut expected_duty,
    );
    lighting.observe_sample(&riding, None);
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            telemetry: Some(&riding.display_sample()),
            prefs: &prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::super::charge::ChargeState::None,
            flags: 0,
            phase: 2,
            dt_ms: 25,
        },
    );
    assert_eq!(
        p.pixels, expected_duty,
        "high-duty gauge must still override AnimSlot::Ride"
    );
}

#[test]
fn charging_with_unknown_soc_pulses_white_not_red() {
    let mut lighting = super::super::lighting::Lighting::new();
    let prefs = Preferences::defaults();
    let mut p = Mock::default();
    let parked = safe_telemetry();

    lighting.observe_sample(&parked, None);
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            telemetry: Some(&parked.display_sample()),
            prefs: &prefs,
            mode: IdleMode::Parked,
            active_slot: None,
            charge_state: super::super::charge::ChargeState::Charging,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 0,
            dt_ms: 25,
        },
    );
    assert_eq!(p.pixels[0][0], p.pixels[0][1]);
    assert_eq!(p.pixels[0][1], p.pixels[0][2]);
    assert!(p.pixels[0][0] > 0, "unknown SoC charging LED must pulse");
    assert_eq!(p.pixels[1..], [[0; 3]; BAR_PIXELS - 1]);

    // Known <20% SoC still pulses red.
    lighting.observe_battery(Percent::try_new(10).unwrap());
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            telemetry: Some(&parked.display_sample()),
            prefs: &prefs,
            mode: IdleMode::Parked,
            active_slot: None,
            charge_state: super::super::charge::ChargeState::Charging,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 0,
            dt_ms: 25,
        },
    );
    assert!(p.pixels[0][0] > 0);
    assert_eq!(p.pixels[0][1], 0);
    assert_eq!(p.pixels[0][2], 0);
}

#[test]
fn charging_at_zero_soc_keeps_one_red_pixel_on_the_production_renderer() {
    use super::super::charge::ChargeState;

    let render = |soc: Option<u8>, state: ChargeState, brightness: u8| {
        let mut lighting = super::super::lighting::Lighting::new();
        let mut prefs = Preferences::defaults();
        prefs.status_brightness = Percent::try_new(brightness).unwrap();
        prefs.set_animation(AnimSlot::Idle, Effect::Off);
        let mut p = Mock::default();
        let parked = safe_telemetry();
        lighting.observe_sample(&parked, None);
        if let Some(soc) = soc {
            lighting.observe_battery(Percent::try_new(soc).unwrap());
        }
        lighting.render_pixels(
            &mut p,
            &super::super::lighting::LightingInput {
                telemetry: Some(&parked.display_sample()),
                prefs: &prefs,
                mode: IdleMode::Parked,
                active_slot: None,
                charge_state: state,
                flags: super::super::lighting::LIGHT_SAFE,
                phase: 64,
                dt_ms: 4,
            },
        );
        p.pixels
    };

    let mut one_red = [[0; 3]; BAR_PIXELS];
    one_red[0] = [192, 0, 0];
    assert_eq!(render(Some(0), ChargeState::Charging, 100), one_red);
    assert_eq!(render(Some(1), ChargeState::Charging, 100), one_red);
    assert_eq!(render(Some(10), ChargeState::Charging, 100), one_red);

    let mut two_orange = [[0; 3]; BAR_PIXELS];
    two_orange[0] = [192, 96, 0];
    two_orange[1] = [192, 96, 0];
    assert_eq!(render(Some(20), ChargeState::Charging, 100), two_orange);

    let mut one_white = [[0; 3]; BAR_PIXELS];
    one_white[0] = [192; 3];
    assert_eq!(render(None, ChargeState::Charging, 100), one_white);

    assert_eq!(
        render(Some(100), ChargeState::Full, 100),
        [[50, 150, 50]; BAR_PIXELS]
    );

    let mut dim_red = [[0; 3]; BAR_PIXELS];
    dim_red[0] = [96, 0, 0];
    assert_eq!(render(Some(0), ChargeState::Charging, 0), dim_red);

    let mut noncharging = [[0; 3]; BAR_PIXELS];
    noncharging[..8].fill([255; 3]);
    assert_eq!(render(Some(80), ChargeState::None, 100), noncharging);
}
