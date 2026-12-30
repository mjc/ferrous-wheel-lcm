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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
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
    let mut ride_app = App::<lcm_core::PintV, false>::new(&mut ride_p);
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
    for (name, initial_frame, status_leds_enabled) in [
        ("charging", charging_frame(600), true),
        (
            "critical_battery",
            refloat_frame(
                lcm_core::RefloatState::FaultStartup,
                FootpadState::None,
                0,
                460,
                None,
                &[],
            ),
            true,
        ),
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
        ),
        ("fault", fault_frame(3), true),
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
        ),
        ("status_leds_off", parked_frame(), false),
    ] {
        let mut hp = Mock {
            reply: Some(initial_frame),
            ..Mock::default()
        };
        let mut happ = App::<lcm_core::PintV, false>::new(&mut hp);
        happ.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
        happ.store.prefs.enable_status_leds = status_leds_enabled;
        let _ = happ.step(&mut hp, &mut [0; lcm_core::MAX_FRAME]);

        happ.store.prefs.enable_status_leds = true;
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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    app.store.prefs.headlight_preset = lcm_core::prefs::HeadlightPreset::Full;

    let mut expected = [[0; 3]; BAR_PIXELS];
    let mut ref_anim = Animator::new();

    // Verify Lock beats StatusBar (footpads) and Off (!enable_status_leds).
    app.store.prefs.enable_status_leds = false;
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::Disabled,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim.render_lock_breathe(96, &mut expected);
    assert_eq!(p.pixels, expected, "Lock must beat footpads and status-off");

    // Verify PresetPreview beats Lock.
    app.store.prefs.enable_status_leds = true;
    app.lighting.set_preview_ms(900);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim = Animator::new();
    let expected_intensity = vesc_math::scale_ratio_floor::<255, 900, 900>(824).to_le_bytes()[0];
    ref_anim.render_preset_preview(
        app.store.prefs.headlight_preset,
        expected_intensity,
        &mut expected,
    );
    assert_eq!(p.pixels, expected, "PresetPreview must beat Lock");

    // Verify CriticalBattery beats PresetPreview and renders non-black pulse.
    // Use a fresh App so the battery EMA starts at the critical voltage (46.0 V).
    let mut crit_app = App::<lcm_core::PintV, false>::new(&mut p);
    crit_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    crit_app.lighting.set_preview_ms(500);
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        460,
        None,
        &[],
    ));
    let _ = crit_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    let est = {
        let mut b = BatteryEstimator::default();
        b.update(
            Board::PintV,
            lcm_core::Decivolts::try_new(460).unwrap(),
            lcm_core::CentiampCurrent::ZERO,
        )
    };
    ref_anim.render_critical_battery_pulse(
        crit_app.tick,
        scale_percent(crit_app.store.prefs.status_brightness.get()).max(64),
        &mut expected,
    );
    assert_eq!(
        p.pixels, expected,
        "CriticalBattery must beat PresetPreview"
    );

    // Verify Charging beats CriticalBattery.
    p.reply = Some(charging_frame(460));
    let _ = crit_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim.render_charging(
        est.percent,
        crit_app.tick,
        scale_percent(crit_app.store.prefs.status_brightness.get()).max(128),
        &mut expected,
    );
    assert_eq!(
        p.pixels, expected,
        "Charging progress bar at low SOC must beat CriticalBattery pulse"
    );

    // Verify Fault beats Charging, PresetPreview still decrements under Fault, and Handtest beats Fault.
    let mut f_app = App::<lcm_core::PintV, false>::new(&mut p);
    f_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    f_app.lighting.set_preview_ms(500);
    p.reply = Some(fault_frame(3));
    let _ = f_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        f_app.lighting.preview_ms(),
        500 - 76,
        "Fault overlay must still decrement PresetPreview"
    );
    ref_anim = Animator::new();
    ref_anim.render_fault_bar(NonZeroU8::new(3).unwrap(), f_app.tick, 255, &mut expected);
    assert_eq!(p.pixels, expected, "Fault must beat PresetPreview");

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

    // Handtest closes the menu via App::step's parked guard, then shows handtest.
    let mut m_app = App::<lcm_core::PintV, false>::new(&mut p);
    m_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(parked_frame());
    click_sequence(&mut m_app, &mut p, 4);
    assert!(m_app.menu.is_active());
    p.reply = Some(handtest_frame(FootpadState::Right));
    let _ = m_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(!m_app.menu.is_active());
    ref_anim.render_handtest_idle(
        FootpadState::Right,
        m_app.tick,
        scale_percent(m_app.store.prefs.status_brightness.get()).max(128),
        &mut expected,
    );
    assert_eq!(p.pixels, expected, "Handtest must close menu and render");

    // Verify Lighting's direct overlay precedence: ShutdownFlash > Menu > Handtest > Fault.
    let mut direct_lighting = Lighting::new();
    let mut ht_fault_sample = safe_telemetry();
    ht_fault_sample.source = Source::Refloat {
        state: lcm_core::RefloatState::FaultStartup,
        handtest: true,
        brightness: None,
    };
    ht_fault_sample.pads = FootpadState::Right;
    ht_fault_sample.fault = NonZeroU8::new(3);
    let menu_open = MenuStatus::Open {
        category: MenuCategory::StatusBrightness,
        preview: crate::menu::MenuPreview::StatusBrightness(Percent::try_new(60).unwrap()),
    };
    let direct_prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    direct_lighting.observe_sample(Board::PintV, ht_fault_sample, None);
    direct_lighting.render::<lcm_core::PintV, _>(
        &mut p,
        LightingInput {
            telemetry: Some(&ht_fault_sample),
            prefs: &direct_prefs,
            mode: IdleMode::Active,
            menu_status: menu_open,
            charge_state: super::super::trackers::ChargeState::None,
            external_shutdown: false,
            comm_timeout_fault: false,
            safe: true,
            imu_lifted: false,
            imu_rolled_on_side: false,
            roll_negative: false,
            phase: 2,
            dt_ms: 76,
        },
    );
    assert_eq!(
        p.pixels,
        [[scale_percent(60); 3]; BAR_PIXELS],
        "Menu must beat Handtest and Fault"
    );

    direct_lighting.render::<lcm_core::PintV, _>(
        &mut p,
        LightingInput {
            telemetry: Some(&ht_fault_sample),
            prefs: &direct_prefs,
            mode: IdleMode::ShuttingDown,
            menu_status: menu_open,
            charge_state: super::super::trackers::ChargeState::None,
            external_shutdown: false,
            comm_timeout_fault: false,
            safe: true,
            imu_lifted: false,
            imu_rolled_on_side: false,
            roll_negative: false,
            phase: 8,
            dt_ms: 76,
        },
    );
    assert_eq!(
        p.pixels,
        [[255, 0, 0]; BAR_PIXELS],
        "ShutdownFlash must beat Menu, Handtest, and Fault when tick & 4 == 0"
    );

    // Verify Fault overlay over Rainbow still advances animator phase.
    let mut a_app = App::<lcm_core::PintV, false>::new(&mut p);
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

    // ShutdownFlash beats Menu when tick & 4 == 0, and Menu wins again when tick & 4 != 0.
    let mut s_app = App::<lcm_core::PintV, false>::new(&mut p);
    s_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(parked_frame());
    while s_app.idle.mode() != IdleMode::ShuttingDown {
        let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    s_app.tick = 3; // next tick is 4 (4 & 4 == 4 != 0)
    let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_ne!(p.pixels, [[255, 0, 0]; BAR_PIXELS]);
    s_app.tick = 7; // next tick is 8 (8 & 4 == 0)
    let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[255, 0, 0]; BAR_PIXELS]);

    // StatusBar (!enable_status_leds overridden by footpads / high duty).
    let mut sb_app = App::<lcm_core::PintV, false>::new(&mut p);
    sb_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    sb_app.store.prefs.enable_status_leds = false;
    p.reply = Some(parked_frame());
    let _ = sb_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);
    let mut pad_sample = safe_telemetry();
    pad_sample.pads = FootpadState::Left;
    Display::status_bar_with_options(
        Percent::try_new(Board::PintV.battery(600)).unwrap(),
        &pad_sample,
        255,
        true,
        None,
        true,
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
