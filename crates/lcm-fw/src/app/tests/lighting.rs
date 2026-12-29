use super::*;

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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    app.store.prefs.enable_status_leds = true;
    app.buzzer.step(
        0,
        app.store.prefs.duty_alert_pct,
        false,
        false,
        Some(ToneId::Startup),
    );
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(p.pixels.iter().any(|pixel| *pixel != [0; 3]));
    assert!(p.buzz);
    assert!(p.led);
    assert_eq!(p.delay, crate::power::IDLE_TICK_MS);
}

#[test]
fn refloat_telemetry_updates_remote_brightness_baseline() {
    let brightness = LcmBrightness::new(
        Percent::try_new(80).unwrap(),
        Percent::try_new(60).unwrap(),
        Percent::try_new(40).unwrap(),
    );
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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.lighting.baseline(), Some(brightness));
}
#[test]
fn framed_imu_suppresses_lifted_light_tracks_side_roll_and_expires_on_miss() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let payload = imu_payload(0x3fc9_0fdb, 0x3fc9_0fdb);
    for _ in 0..7 {
        p.reply = Some(parked_frame());
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    p.reply = Some(frame(&payload));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(app.imu.lifted());
    assert_eq!(app.lighting.fader_target(), Headlight::OFF);
    for _ in 0..3 {
        for _ in 0..7 {
            p.reply = Some(parked_frame());
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        p.reply = Some(frame(&payload));
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(app.imu.rolled_on_side());
    // Missed IMU polls must expire stale lifted/rolled state.
    for _ in 0..usize::from(IMU_STALE_MISSES) {
        for _ in 0..7 {
            p.reply = Some(parked_frame());
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        p.reply = None;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(!app.imu.lifted());
    assert!(!app.imu.rolled_on_side());
}
fn imu_payload(roll: u32, pitch: u32) -> [u8; 11] {
    let mut payload = [0; 11];
    payload[0] = 65;
    payload[2] = 3;
    payload[3..7].copy_from_slice(&roll.to_be_bytes());
    payload[7..11].copy_from_slice(&pitch.to_be_bytes());
    payload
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
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);

    // Default Idle effect is Effect::Battery: must match Display::render real SOC gauge.
    let mut parked = safe_telemetry();
    parked.decivolts = lcm_core::Decivolts::try_new(560).unwrap();
    let expected_battery = Display::default().render(Board::PintV, &parked).pixels;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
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
    let expected_pad = Display::default().render(Board::PintV, &with_pad).pixels;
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
    let expected_duty = Display::default().render(Board::PintV, &high_duty).pixels;
    p.reply = Some(riding_frame(85));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, expected_duty);
}

#[test]
fn status_bar_uses_battery_estimator_and_custom_curve_instead_of_raw_voltage() {
    // Custom 15S curve shifted far below built-in VTC6 so raw voltage and
    // CustomCurve disagree visibly on the ordinary status bar.
    let curve = lcm_core::battery::CustomCurve::try_new(
        15,
        [3200, 3300, 3400, 3500, 3600, 3700, 3800, 3900, 4000, 4200],
    )
    .unwrap();
    let prefs = Preferences::defaults();
    let mut telemetry = safe_telemetry();
    telemetry.decivolts = lcm_core::Decivolts::try_new(560).unwrap();

    // First verify CustomCurve drives the ordinary parked status bar.
    let mut p = Mock::default();
    let mut lighting = super::super::lighting::Lighting::new(Some(curve));
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            board: Board::PintV,
            telemetry: Some(telemetry),
            prefs: &prefs,
            mode: IdleMode::Active,
            menu_status: MenuStatus::Closed,
            safe: true,
            imu_lifted: false,
            imu_rolled_on_side: false,
            tick: 1,
        },
    );
    let mut expected_custom = [[0; 3]; lcm_core::anim::BAR_PIXELS];
    let custom_pct = lcm_core::battery::BatteryEstimator::default()
        .update(Board::PintV, telemetry.decivolts, 0, Some(&curve))
        .percent;
    Display::status_bar_for_percent(custom_pct, &telemetry, &mut expected_custom);
    let mut raw_builtin = [[0; 3]; lcm_core::anim::BAR_PIXELS];
    Display::status_bar(Board::PintV, &telemetry, &mut raw_builtin);
    assert_ne!(expected_custom, raw_builtin);
    assert_eq!(p.pixels, expected_custom);

    // Next verify IR-compensated riding voltage drives the status bar when raw
    // terminal voltage would sit in a different zone.
    let mut sagged = safe_telemetry();
    sagged.source = Source::Refloat {
        state: lcm_core::RefloatState::Running,
        handtest: false,
        brightness: None,
    };
    sagged.motion = Motion::Riding {
        duty: 20,
        inverted: false,
    };
    sagged.decivolts = lcm_core::Decivolts::try_new(520).unwrap();
    sagged.input_centiamps = 1500;
    let mut ride_prefs = prefs;
    ride_prefs.set_animation(AnimSlot::Ride, Effect::Battery);
    let mut sag_lighting = super::super::lighting::Lighting::new(None);
    sag_lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            board: Board::PintV,
            telemetry: Some(sagged),
            prefs: &ride_prefs,
            mode: IdleMode::Active,
            menu_status: MenuStatus::Closed,
            safe: false,
            imu_lifted: false,
            imu_rolled_on_side: false,
            tick: 2,
        },
    );
    let compensated = lcm_core::battery::BatteryEstimator::default()
        .update(Board::PintV, sagged.decivolts, sagged.input_centiamps, None)
        .percent;
    let mut expected_compensated = [[0; 3]; lcm_core::anim::BAR_PIXELS];
    Display::status_bar_for_percent(compensated, &sagged, &mut expected_compensated);
    let mut raw_sagged = [[0; 3]; lcm_core::anim::BAR_PIXELS];
    Display::status_bar(Board::PintV, &sagged, &mut raw_sagged);
    assert_ne!(expected_compensated, raw_sagged);
    assert_eq!(p.pixels, expected_compensated);
}
