use super::*;

fn boot_test_prefs(boot: Effect, idle: Effect, ride: Effect) -> Preferences {
    let mut prefs = Preferences::defaults();
    prefs.status_brightness = Percent::MAX;
    prefs.personal_color_hue = 0;
    prefs.set_animation(AnimSlot::Boot, boot);
    prefs.set_animation(AnimSlot::Idle, idle);
    prefs.set_animation(AnimSlot::Ride, ride);
    prefs
}

fn expected_solid_red(intensity: u8) -> [[u8; 3]; BAR_PIXELS] {
    let mut pixels = [[0; 3]; BAR_PIXELS];
    let mut anim = Animator::new();
    anim.render_effect(Effect::Solid, 0, intensity, &mut pixels);
    pixels
}

fn fault_frame(fault: u8) -> [u8; 24] {
    let mut payload = [0u8; 12];
    payload[0] = 36;
    payload[1] = 101;
    payload[2] = 24;
    payload[3] = lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f;
    payload[4] = fault;
    let v = 600i16.to_be_bytes();
    payload[10] = v[0];
    payload[11] = v[1];
    frame(&payload)
}

fn handtest_frame(pads: FootpadState) -> [u8; 24] {
    let mut payload = [0u8; 12];
    payload[0] = 36;
    payload[1] = 101;
    payload[2] = 24;
    payload[3] =
        (lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f) | ((pads.id() & 0x03) << 4) | 0x80;
    let v = 600i16.to_be_bytes();
    payload[10] = v[0];
    payload[11] = v[1];
    frame(&payload)
}

fn charging_frame(decivolts: u16) -> [u8; 24] {
    refloat_frame(
        lcm_core::RefloatState::Charging,
        FootpadState::None,
        0,
        decivolts,
        None,
        &[],
    )
}

#[test]
fn boot_animation_is_one_shot_and_does_not_repeat_at_tick_257() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    let boot_pixels = expected_solid_red(255);

    // Tick 1: first eligible parked frame plays Boot (4,000 ms = 53 ticks at 76 ms).
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.tick, 1);
    assert_eq!(p.pixels, boot_pixels);

    // Advance past 4,000 ms boot duration + ~750 ms fade-to-black.
    for _ in 2..=95 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);

    // Advance through tick 256 -> tick 257 (wrapped u8 tick == 1).
    for _ in 96..=257 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(app.tick, 1);
    assert_eq!(
        p.pixels, [[0; 3]; BAR_PIXELS],
        "Boot animation must not repeat when u8 tick wraps back to 1 at tick 257"
    );
}

#[test]
fn boot_animation_waits_for_first_telemetry_and_skips_when_riding_or_overridden() {
    // First telemetry frame missed -> plays Boot once when parked telemetry arrives on tick 2.
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    let boot_pixels = expected_solid_red(255);

    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);
    assert_eq!(p.lights, Headlight::OFF);

    p.reply = Some(parked_frame());
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        p.pixels, boot_pixels,
        "Boot should play on the first eligible parked telemetry frame after a missed tick 1"
    );

    for _ in 0..95 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);

    // First telemetry is riding -> must NOT show Boot late when parked later.
    let mut ride_p = Mock::default();
    let mut ride_app = App::new(&mut ride_p);
    ride_app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    let _ = ride_app.step(&mut ride_p, &mut [0; lcm_core::MAX_FRAME]);
    ride_p.reply = Some(riding_frame(20));
    let _ = ride_app.step(&mut ride_p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(ride_p.pixels, [[0; 3]; BAR_PIXELS]);
    ride_p.reply = Some(parked_frame());
    let _ = ride_app.step(&mut ride_p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        ride_p.pixels, [[0; 3]; BAR_PIXELS],
        "Boot must not show late after riding"
    );

    // First telemetry is a higher-priority condition -> must NOT show Boot late once cleared.
    for (name, initial_frame, status_leds_enabled, low_soc) in [
        ("charging", charging_frame(600), true, false),
        ("critical_battery", parked_frame(), true, true),
        (
            "locked",
            refloat_frame(
                lcm_core::RefloatState::Disabled,
                FootpadState::None,
                0,
                600,
                None,
                &[],
            ),
            true,
            false,
        ),
        ("fault", fault_frame(3), true, false),
        (
            "footpad",
            refloat_frame(
                lcm_core::RefloatState::FaultStartup,
                FootpadState::Left,
                0,
                600,
                None,
                &[],
            ),
            true,
            false,
        ),
        ("status_leds_off", parked_frame(), false, false),
    ] {
        let mut hp = Mock {
            reply: Some(initial_frame),
            ..Mock::default()
        };
        let mut happ = App::new(&mut hp);
        happ.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
        happ.store
            .prefs
            .set_flag(Preferences::FLAG_STATUS_LEDS, status_leds_enabled);
        if low_soc {
            happ.lighting.observe_battery(Percent::try_new(3).unwrap());
        }
        let _ = happ.step(&mut hp, &mut [0; lcm_core::MAX_FRAME]);

        happ.store
            .prefs
            .set_flag(Preferences::FLAG_STATUS_LEDS, true);
        if low_soc {
            happ.lighting.observe_battery(Percent::try_new(80).unwrap());
        }
        hp.reply = Some(parked_frame());
        let _ = happ.step(&mut hp, &mut [0; lcm_core::MAX_FRAME]);
        assert_ne!(
            hp.pixels, boot_pixels,
            "Boot must not show late after {name}"
        );
        // After the ~750 ms fade-to-black completes, Off renders completely dark.
        for _ in 0..40 {
            let _ = happ.step(&mut hp, &mut [0; lcm_core::MAX_FRAME]);
        }
        assert_eq!(
            hp.pixels, [[0; 3]; BAR_PIXELS],
            "Off must fade cleanly to black after {name}"
        );
    }
}

#[test]
fn display_scene_precedence_and_override_state_advancement() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    app.store.prefs.headlight_preset = lcm_core::prefs::HeadlightPreset::Full;

    let mut expected = [[0; 3]; BAR_PIXELS];
    let mut ref_anim = Animator::new();

    // Verify Lock beats StatusBar (footpads) and Off (!enable_status_leds).
    app.store
        .prefs
        .set_flag(Preferences::FLAG_STATUS_LEDS, false);
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::Disabled,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim.render_effect(Effect::Breathe, 0, 96, &mut expected);
    assert_eq!(p.pixels, expected, "Lock must beat footpads and status-off");

    // Verify CriticalBattery renders non-black pulse when parked.
    let mut crit_app = App::new(&mut p);
    crit_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    let crit_pct = Percent::try_new(3).unwrap();
    crit_app.lighting.observe_battery(crit_pct);
    p.reply = Some(parked_frame());
    let _ = crit_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    let crit_intensity = scale_percent(crit_app.store.prefs.status_brightness.get()).max(64);
    let crit_pulse = lcm_core::anim::scale_u8(
        crit_intensity,
        26 + lcm_core::anim::scale_u8(229, lcm_core::anim::tri_wave(crit_app.tick)),
    );
    expected = [[crit_pulse, 0, 0]; BAR_PIXELS];
    assert_eq!(
        p.pixels, expected,
        "CriticalBattery must render non-black pulse"
    );

    // Verify Charging beats CriticalBattery.
    p.reply = Some(charging_frame(460));
    let _ = crit_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    let chg_intensity = scale_percent(crit_app.store.prefs.status_brightness.get()).max(128);
    let chg_pulse = lcm_core::anim::pulse_half(chg_intensity, crit_app.tick);
    lcm_core::anim::fill_bar(
        &mut expected,
        lcm_core::anim::ceil_div_by_10(crit_pct.get()),
        [chg_pulse, 0, 0],
    );
    assert_eq!(
        p.pixels, expected,
        "Charging progress bar at low SOC must beat CriticalBattery pulse"
    );

    // Verify Fault beats Charging, and Handtest beats Fault.
    let mut f_app = App::new(&mut p);
    f_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(fault_frame(3));
    let _ = f_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim = Animator::new();
    let fault_rgb = if (f_app.tick >> 5) & 1 == 0 {
        [255, 0, 0]
    } else {
        [63, 0, 0]
    };
    lcm_core::anim::fill_bar(&mut expected, 3, fault_rgb);
    assert_eq!(p.pixels, expected, "Fault must render fault bar");

    // Handtest beats Fault (Surfdado pulsing amber + outer blue pads).
    let mut ht_payload = [0u8; 12];
    ht_payload[0] = 36;
    ht_payload[1] = 101;
    ht_payload[2] = 24;
    ht_payload[3] = (lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f)
        | ((FootpadState::Left.id() & 0x03) << 4)
        | 0x80;
    ht_payload[4] = 3;
    let v = 600i16.to_be_bytes();
    ht_payload[10] = v[0];
    ht_payload[11] = v[1];
    p.reply = Some(frame(&ht_payload));
    let _ = f_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim.render_handtest_idle(
        FootpadState::Left,
        f_app.tick,
        scale_percent(f_app.store.prefs.status_brightness.get()).max(128),
        &mut expected,
    );
    assert_eq!(p.pixels, expected, "Handtest must beat Fault");

    // Handtest closes the slot via App::step's parked guard, then shows handtest.
    let mut m_app = App::new(&mut p);
    m_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(parked_frame());
    click_sequence(&mut m_app, &mut p, 4);
    assert!(m_app.menu.is_active());
    p.reply = Some(handtest_frame(FootpadState::Right));
    let _ = m_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    let _ = m_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(!m_app.menu.is_active());
    ref_anim.render_handtest_idle(
        FootpadState::Right,
        m_app.tick,
        scale_percent(m_app.store.prefs.status_brightness.get()).max(128),
        &mut expected,
    );
    assert_eq!(p.pixels, expected, "Handtest must close menu and render");

    // Verify Lighting's direct overlay precedence: ShutdownFlash > Slot > Handtest > Fault.
    let mut direct_lighting = Lighting::new();
    let mut ht_fault_sample = safe_telemetry();
    ht_fault_sample.source = Source::Refloat {
        state: lcm_core::RefloatState::FaultStartup,
        handtest: true,
        brightness: None,
    };
    ht_fault_sample.pads = FootpadState::Right;
    ht_fault_sample.fault = NonZeroU8::new(3);
    let direct_prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    direct_lighting.observe_sample(&ht_fault_sample, None);
    direct_lighting.render(
        &mut p,
        LightingInput {
            telemetry: Some(&ht_fault_sample.display_sample()),
            prefs: &direct_prefs,
            mode: IdleMode::Active,
            active_slot: Some(SettingSlot::DutyAlarm),
            charge_state: super::super::charge::ChargeState::None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 2,
            dt_ms: 76,
        },
    );
    assert_eq!(
        p.pixels[..7],
        [[255, 0, 0]; 7],
        "DutyAlarm slot preview (70% = 7 red LEDs) must beat Handtest and Fault"
    );
    assert_eq!(p.pixels[7..], [[0; 3]; 3]);

    direct_lighting.render(
        &mut p,
        LightingInput {
            telemetry: Some(&ht_fault_sample.display_sample()),
            prefs: &direct_prefs,
            mode: IdleMode::ShuttingDown,
            active_slot: Some(SettingSlot::DutyAlarm),
            charge_state: super::super::charge::ChargeState::None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 8,
            dt_ms: 76,
        },
    );
    assert_eq!(
        p.pixels,
        [[255, 0, 0]; BAR_PIXELS],
        "ShutdownFlash must beat Slot, Handtest, and Fault when tick & 16 == 0"
    );

    // Verify Fault overlay over Rainbow still advances animator phase.
    let mut a_app = App::new(&mut p);
    a_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(fault_frame(2));
    let _ = a_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]); // advances Rainbow phase 0 -> 1
    p.reply = Some(parked_frame());
    let _ = a_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]); // renders Rainbow phase 1
    let mut phase_ref = Animator::new();
    let mut dummy = [[0; 3]; BAR_PIXELS];
    phase_ref.render_effect(Effect::Rainbow, 0, 255, &mut dummy); // phase 0 -> 1
    phase_ref.render_effect(Effect::Rainbow, 0, 255, &mut expected); // phase 1 -> 2
    assert_eq!(
        p.pixels, expected,
        "Rainbow animator phase must still advance while shadowed by Fault overlay"
    );

    // ShutdownFlash beats Menu when tick & 16 == 0, and Menu wins again when tick & 16 != 0.
    let mut s_app = App::new(&mut p);
    s_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        580,
        None,
        &[],
    ));
    while s_app.idle.mode() != IdleMode::ShuttingDown {
        if s_app.idle.mode() >= IdleMode::Dozing {
            p.reply = Some(refloat_frame(
                lcm_core::RefloatState::FaultStartup,
                FootpadState::None,
                0,
                576,
                None,
                &[],
            ));
        }
        let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    s_app.tick = 15; // next tick is 16 (16 & 16 == 16 != 0)
    let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_ne!(p.pixels, [[255, 0, 0]; BAR_PIXELS]);
    s_app.tick = 31; // next tick is 32 (32 & 16 == 0)
    let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[255, 0, 0]; BAR_PIXELS]);

    // StatusBar (!enable_status_leds overridden by footpads / high duty).
    let mut sb_app = App::new(&mut p);
    sb_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    sb_app
        .store
        .prefs
        .set_flag(Preferences::FLAG_STATUS_LEDS, false);
    p.reply = Some(parked_frame());
    let _ = sb_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);
    let mut pad_sample = safe_telemetry();
    pad_sample.pads = FootpadState::Left;
    status_bar_with_options(
        Percent::MAX,
        &pad_sample,
        255,
        70,
        None,
        false,
        &mut expected,
    );
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = sb_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, expected, "Footpads must beat status-off");
}

fn arb_setting_slot() -> impl Strategy<Value = SettingSlot> {
    prop::sample::select(
        &[
            SettingSlot::Brightness,
            SettingSlot::BarLook,
            SettingSlot::DutyAlarm,
            SettingSlot::IdleTimeout,
        ][..],
    )
}

fn arb_charge_state() -> impl Strategy<Value = super::super::charge::ChargeState> {
    use super::super::charge::ChargeState;
    prop::sample::select(&[ChargeState::None, ChargeState::Charging, ChargeState::Full][..])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn lighting_overlay_precedence_matrix(
        has_telemetry in any::<bool>(),
        ext_shutdown in any::<bool>(),
        mode in prop::sample::select(&[IdleMode::Active, IdleMode::Parked, IdleMode::Dozing, IdleMode::ShuttingDown][..]),
        active_slot in prop::option::of(arb_setting_slot()),
        menu_marker in any::<bool>(),
        toggle_flash in prop::option::of(any::<bool>()),
        handtest in any::<bool>(),
        comm_fault in any::<bool>(),
        fault_code in prop::option::of(1u8..=15u8),
        charge_state in arb_charge_state(),
        soc_pct in prop::option::of(0u8..=100u8),
        pads in arb_footpad(),
        phase in any::<u8>(),
        prefs in arb_prefs(),
    ) {
        use super::super::lighting::{LIGHT_COMM_FAULT, LIGHT_EXT_SHUTDOWN, LIGHT_MENU_MARKER, LIGHT_SAFE};

        let mut p = Mock::default();
        let mut lighting = Lighting::new();
        if let Some(pct) = soc_pct {
            lighting.observe_battery(Percent::try_new(pct).unwrap());
        }
        let mut t = safe_telemetry();
        t.source = Source::Refloat {
            state: lcm_core::RefloatState::FaultStartup,
            handtest,
            brightness: None,
        };
        t.pads = pads;
        t.fault = fault_code.and_then(NonZeroU8::new);
        if has_telemetry {
            lighting.observe_sample(&t, None);
        }
        if let Some(en) = toggle_flash {
            lighting.trigger_toggle_flash(en);
        }

        let flags = LIGHT_SAFE
            | if ext_shutdown { LIGHT_EXT_SHUTDOWN } else { 0 }
            | if comm_fault { LIGHT_COMM_FAULT } else { 0 }
            | if menu_marker { LIGHT_MENU_MARKER } else { 0 };
        let dt_ms = 20u16;
        lighting.render_pixels(
            &mut p,
            &LightingInput {
                telemetry: has_telemetry.then_some(&t.display_sample()),
                prefs: &prefs,
                mode,
                active_slot,
                charge_state,
                flags,
                phase,
                dt_ms,
            },
        );

        if !has_telemetry {
            if ext_shutdown {
                let end = usize::from(10 - lcm_core::anim::rem_by_10(phase >> 3));
                prop_assert_eq!(&p.pixels[..end], &[[255, 0, 0]; BAR_PIXELS][..end]);
                prop_assert_eq!(&p.pixels[end..], &[[0; 3]; BAR_PIXELS][end..]);
            } else if comm_fault {
                let level = 16 + lcm_core::anim::scale_u8(64, lcm_core::anim::tri_wave(phase));
                prop_assert_eq!(p.pixels, [[level, 0, level]; BAR_PIXELS]);
            } else {
                prop_assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);
            }
            return Ok(());
        }

        if ext_shutdown {
            let end = usize::from(10 - lcm_core::anim::rem_by_10(phase >> 3));
            prop_assert_eq!(&p.pixels[..end], &[[255, 0, 0]; BAR_PIXELS][..end]);
            prop_assert_eq!(&p.pixels[end..], &[[0; 3]; BAR_PIXELS][end..]);
        } else if mode == IdleMode::ShuttingDown && phase & 16 == 0 {
            prop_assert_eq!(p.pixels, [[255, 0, 0]; BAR_PIXELS]);
        } else if let Some(slot) = active_slot {
            if menu_marker {
                let idx = usize::from(slot.number() - 1);
                prop_assert_eq!(p.pixels[idx], [0, 200, 200]);
            } else {
                match slot {
                    SettingSlot::Brightness => {
                        let count = usize::from(lcm_core::anim::ceil_div_by_10(
                            prefs.headlight_preset.percent().get(),
                        ));
                        prop_assert_eq!(&p.pixels[..count], &[[200; 3]; BAR_PIXELS][..count]);
                        prop_assert_eq!(&p.pixels[count..], &[[0; 3]; BAR_PIXELS][count..]);
                    }
                    SettingSlot::DutyAlarm => {
                        let count = usize::from(7 + prefs.duty_alert_pct.stop_index());
                        prop_assert_eq!(&p.pixels[..count], &[[255, 0, 0]; BAR_PIXELS][..count]);
                        prop_assert_eq!(&p.pixels[count..], &[[0; 3]; BAR_PIXELS][count..]);
                    }
                    SettingSlot::IdleTimeout => {
                        let rgb = if prefs.idle_timeout_enabled() {
                            [0, 200, 0]
                        } else {
                            [200, 0, 0]
                        };
                        prop_assert_eq!(p.pixels, [rgb; BAR_PIXELS]);
                    }
                    SettingSlot::BarLook => {}
                }
            }
        } else if let Some(enabled) = toggle_flash {
            let intensity = vesc_math::scale_ratio_floor::<255, 500, 500>(u32::from(500 - dt_ms))
                .to_le_bytes()[0];
            let rgb = if enabled { [0, intensity, 0] } else { [intensity, 0, 0] };
            prop_assert_eq!(p.pixels, [rgb; BAR_PIXELS]);
        } else if handtest {
            let mut expected = [[0; 3]; BAR_PIXELS];
            let mut anim = Animator::new();
            let st_int = scale_percent(prefs.status_brightness.get()).max(128);
            anim.render_handtest_idle(pads, phase, st_int, &mut expected);
            prop_assert_eq!(p.pixels, expected);
        } else if comm_fault {
            let level = 16 + lcm_core::anim::scale_u8(64, lcm_core::anim::tri_wave(phase));
            prop_assert_eq!(p.pixels, [[level, 0, level]; BAR_PIXELS]);
        } else if let Some(code) = fault_code {
            let count = usize::from(code.min(10));
            let blink = if (phase >> 5) & 1 == 0 { 255 } else { 63 };
            prop_assert_eq!(&p.pixels[..count], &[[blink, 0, 0]; BAR_PIXELS][..count]);
            prop_assert_eq!(&p.pixels[count..], &[[0; 3]; BAR_PIXELS][count..]);
        }
    }

    #[test]
    fn boot_animation_never_replays_after_completion_or_override(
        override_kind in 0u8..7u8,
        extra_ticks in 1u8..=40u8,
    ) {
        let (initial_frame, status_leds_on, low_soc) = match override_kind {
            0 => (riding_frame(20), true, false),
            1 => (charging_frame(600), true, false),
            2 => (parked_frame(), true, true),
            3 => (
                refloat_frame(lcm_core::RefloatState::Disabled, FootpadState::None, 0, 600, None, &[]),
                true,
                false,
            ),
            4 => (fault_frame(3), true, false),
            5 => (
                refloat_frame(lcm_core::RefloatState::FaultStartup, FootpadState::Left, 0, 600, None, &[]),
                true,
                false,
            ),
            _ => (parked_frame(), false, false),
        };
        let mut p = Mock {
            reply: Some(initial_frame),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
        app.store.prefs.set_flag(Preferences::FLAG_STATUS_LEDS, status_leds_on);
        if low_soc {
            app.lighting.observe_battery(Percent::try_new(3).unwrap());
        }
        let boot_pixels = expected_solid_red(255);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);

        app.store.prefs.set_flag(Preferences::FLAG_STATUS_LEDS, true);
        if low_soc {
            app.lighting.observe_battery(Percent::try_new(80).unwrap());
        }
        p.reply = Some(parked_frame());
        for _ in 0..extra_ticks {
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            prop_assert_ne!(
                p.pixels,
                boot_pixels,
                "Boot must not replay after override kind {}",
                override_kind
            );
        }
    }
}

#[cfg(feature = "pixel-stream")]
mod pixel_stream {
    use super::*;

    fn packet(seq: u8, pixels: [u8; 30]) -> Vec<u8> {
        packet_at_speed(seq, pixels, 0)
    }

    fn packet_at_speed(seq: u8, pixels: [u8; 30], erpm: i16) -> Vec<u8> {
        let mut body = Vec::from(&riding_frame(35)[2..14]);
        body[6..8].copy_from_slice(&erpm.to_be_bytes());
        body.extend([100, 100, 100, b'R', b'G', b'B', 1, seq]);
        body.extend(pixels);
        seal(&body)
    }

    fn seal(body: &[u8]) -> Vec<u8> {
        let mut out = std::vec![0; body.len()+5];
        out[2..2 + body.len()].copy_from_slice(body);
        assert!(seal_short_frame(&mut out));
        out
    }

    fn render(app: &mut App, p: &mut Mock, ticks: usize) {
        for _ in 0..ticks {
            assert_eq!(
                app.tick_1ms(p, Some(crate::uart::UartIdle::simulated())),
                AppAction::Continue
            );
        }
    }

    #[test]
    fn reversing_with_a_live_stream_swaps_lights_and_preserves_pixel_order() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        app.store.prefs.headlight_brightness = Percent::try_new(4).unwrap();
        let rgb = core::array::from_fn(|i| (i + 1) as u8);
        for (seq, (erpm, after_40ms, after_80ms)) in (0u8..).zip([
            (101_i16, 4, 4),
            (-100, 4, 4),
            (-101, 0, -4),
            (0, -4, -4),
            (100, -4, -4),
            (101, 0, 4),
        ]) {
            let request = app.next_poll_request();
            let frame = packet_at_speed(seq, rgb, erpm);
            app.observe_frame(request.kind(), Some(&frame), &mut p);
            for expected in [after_40ms, after_80ms] {
                render(&mut app, &mut p, 40);
                assert_eq!(p.lights.signed_percent(), expected, "at {erpm} ERPM");
                assert_eq!(p.pixels.as_flattened(), rgb);
            }
        }
    }

    #[test]
    fn arbitrary_rgb_expires_even_when_a_frozen_controller_keeps_replying() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        let rgb = core::array::from_fn(|i| (i * 7 + 1) as u8);
        let frame = packet(255, rgb);
        for n in 0..4 {
            let kind = app.next_poll_request().kind();
            app.observe_frame(kind, Some(&frame), &mut p);
            render(&mut app, &mut p, 41);
            assert_eq!(p.pixels.as_flattened() == rgb, n < 2);
        }
        let kind = app.next_poll_request().kind();
        app.observe_frame(kind, Some(&packet(0, [191; 30])), &mut p);
        render(&mut app, &mut p, 4);
        assert_eq!(p.pixels, [[191; 3]; 10]);
        let kind = app.next_poll_request().kind();
        app.observe_frame(kind, Some(&riding_frame(35)[..17]), &mut p);
        render(&mut app, &mut p, 4);
        assert_ne!(p.pixels, [[191; 3]; 10]);
    }

    #[test]
    fn stream_keeps_local_brightness_off_and_priority_scenes() {
        for (index, expected) in [(None, Some([126; 3])), (Some(4), None), (Some(5), None)] {
            let mut p = Mock::default();
            let mut app = App::new(&mut p);
            app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
            app.store.prefs.status_brightness = Percent::try_new(50).unwrap();
            app.store
                .prefs
                .apply_duty_alarm(lcm_core::prefs::DutyAlertThreshold::try_new(90).unwrap());
            let frame = packet(11, [255; 30]);
            let mut body = frame[2..frame.len() - 3].to_vec();
            if let Some(i) = index {
                body[i] = if i == 4 { 1 } else { 95 };
            }
            let kind = app.next_poll_request().kind();
            app.observe_frame(kind, Some(&seal(&body)), &mut p);
            render(&mut app, &mut p, 8);
            if let Some(pixel) = expected {
                assert_eq!(p.pixels, [pixel; 10]);
            } else {
                assert_ne!(p.pixels, [[126; 3]; 10]);
            }
        }
        for off in [false, true] {
            let mut p = Mock::default();
            let mut app = App::new(&mut p);
            app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
            if off {
                app.store.prefs.apply_bar_effect(Effect::Off);
            } else {
                app.store.prefs.status_brightness = Percent::try_new(0).unwrap();
            }
            let kind = app.next_poll_request().kind();
            app.observe_frame(kind, Some(&packet(1, [255; 30])), &mut p);
            render(&mut app, &mut p, 20);
            assert_eq!(p.pixels, [[0; 3]; 10]);
        }
    }

    #[test]
    fn parked_stream_respects_startup_and_returns_to_the_local_idle_effect() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        let mut body = Vec::from(&parked_frame()[2..14]);
        body.extend([100, 100, 100, b'R', b'G', b'B', 1, 0]);
        body.extend([72; 30]);
        for seq in 0..60 {
            let request = app.next_poll_request();
            if request.kind() == PollKind::Telemetry {
                body[19] = seq;
                app.observe_frame(request.kind(), Some(&seal(&body)), &mut p);
            } else {
                app.observe_frame(request.kind(), None, &mut p);
            }
            render(&mut app, &mut p, 76);
            if seq == 0 {
                assert_eq!(p.pixels, [[0; 3]; 10]);
            }
        }
        assert_eq!(p.pixels, [[72; 3]; 10]);
        let request = app.next_poll_request();
        app.observe_frame(request.kind(), Some(&parked_frame()[..17]), &mut p);
        render(&mut app, &mut p, 8);
        assert_eq!(p.pixels, expected_solid_red(255));
    }

    #[test]
    fn dozing_shows_fresh_pixels_then_falls_back_without_waking() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        app.store.prefs.apply_idle_timeout(true);
        app.store.prefs.set_animation(AnimSlot::Doze, Effect::Solid);
        // Let the boot button debounce before advancing the parked timer.
        render(&mut app, &mut p, 10);
        for _ in 0..crate::power::IDLE_DOZING_AT {
            app.idle.update(false, ShutdownEvidence::Parked);
        }
        let mut body = Vec::from(&parked_frame()[2..14]);
        body.extend([100, 100, 100, b'R', b'G', b'B', 1, 42]);
        body.extend([0, 206, 243].repeat(BAR_PIXELS));
        let request = app.next_poll_request();
        app.observe_frame(request.kind(), Some(&seal(&body)), &mut p);
        render(&mut app, &mut p, 8);
        assert_eq!(app.idle.mode(), IdleMode::Dozing);
        assert_eq!(p.pixels, [[0, 206, 243]; BAR_PIXELS]);

        render(&mut app, &mut p, 120);
        assert_eq!(p.pixels, expected_solid_red(255));
        assert_eq!(app.idle.mode(), IdleMode::Dozing);
    }

    #[test]
    fn auxiliary_pixels_do_not_advance_or_replace_telemetry() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        let request = app.next_poll_request();
        assert_eq!(&request.frame()[5..22], b"FWLCM_0_1_0+RGB1\0");
        app.observe_frame(request.kind(), Some(&packet(1, [255; 30])), &mut p);
        let before = app.telemetry.current();
        app.lighting.observe_battery(Percent::MAX);
        let frame = packet(2, [42; 30]);
        let mut body = frame[2..frame.len() - 3].to_vec();
        body[5] = 46;
        for _ in 0..70 {
            app.observe_frame(PollKind::Pixels, Some(&seal(&body)), &mut p);
        }
        render(&mut app, &mut p, 8);
        assert_eq!(p.pixels, [[42; 3]; 10]);
        assert_eq!(app.telemetry.current(), before);
        assert_eq!(app.lighting.battery_soc().percent(), Some(Percent::MAX));
        assert_eq!(app.tick, 1);
        for i in [2, 3, 12, 15, 18] {
            let mut bad = body.clone();
            bad[i] = 255;
            assert!(lcm_core::decode_rgb_relay(&bad).is_none());
        }
        for n in 0..body.len() {
            assert!(lcm_core::decode_rgb_relay(&body[..n]).is_none());
        }
        body.push(0);
        assert!(lcm_core::decode_rgb_relay(&body).is_none());
        let mut bad_crc = packet(3, [200; 30]);
        bad_crc[30] ^= 1;
        app.observe_frame(PollKind::Pixels, Some(&bad_crc), &mut p);
        render(&mut app, &mut p, 8);
        assert_ne!(p.pixels, [[42; 3]; 10]);
        assert_ne!(p.pixels, [[200; 3]; 10]);
    }
}
