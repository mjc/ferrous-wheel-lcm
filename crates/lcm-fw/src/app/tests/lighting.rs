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
    let payload = vesc_protocol::telemetry::encode_imu_roll_pitch(0x3fc9_0fdb, 0x3fc9_0fdb);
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
    lighting.observe_sample(Board::PintV, telemetry);
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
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
        .update(
            Board::PintV,
            telemetry.decivolts,
            lcm_core::CentiampCurrent::ZERO,
            Some(&curve),
        )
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
    sagged.input_current = lcm_core::CentiampCurrent::from_centiamps(1500);
    let mut ride_prefs = prefs;
    ride_prefs.set_animation(AnimSlot::Ride, Effect::Battery);
    let mut sag_lighting = super::super::lighting::Lighting::new(None);
    sag_lighting.observe_sample(Board::PintV, sagged);
    sag_lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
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
        .update(Board::PintV, sagged.decivolts, sagged.input_current, None)
        .percent;
    let mut expected_compensated = [[0; 3]; lcm_core::anim::BAR_PIXELS];
    Display::status_bar_for_percent(compensated, &sagged, &mut expected_compensated);
    let mut raw_sagged = [[0; 3]; lcm_core::anim::BAR_PIXELS];
    Display::status_bar(Board::PintV, &sagged, &mut raw_sagged);
    assert_ne!(expected_compensated, raw_sagged);
    assert_eq!(p.pixels, expected_compensated);
}

#[test]
fn only_new_samples_advance_the_battery_bar_across_tick_wrap() {
    let mut p = Mock::default();
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    app.store
        .prefs
        .set_animation(AnimSlot::Ride, Effect::Battery);
    app.store
        .prefs
        .set_animation(AnimSlot::Idle, Effect::Battery);
    app.tick = 253;
    let mut rx = [0; lcm_core::MAX_FRAME];
    let parked = |dv| {
        refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            dv,
            None,
            &[],
        )
    };
    p.reply = Some(parked(480));
    app.step(&mut p, &mut rx);
    p.reply = Some(parked(600));
    app.step(&mut p, &mut rx);
    let bar = p.pixels;
    assert_ne!(bar, [[0; 3]; BAR_PIXELS]);

    // Tick zero is the IMU slot. The cached sample is still fresh then.
    let imu = vesc_protocol::telemetry::encode_imu_roll_pitch(0, 0);
    for reply in [Some(frame(&imu)), None, Some(frame(&[9]))] {
        p.reply = reply;
        app.step(&mut p, &mut rx);
        assert_eq!(p.pixels, bar);
    }
    p.reply = Some(parked(600));
    app.step(&mut p, &mut rx);
    assert_ne!(
        p.pixels, bar,
        "an identical new voltage must still advance the filter"
    );
}

#[test]
fn same_frame_embedded_relay_overrides_fresh_remote_brightness() {
    let remote = LcmBrightness::new(
        Percent::try_new(80).unwrap(),
        Percent::try_new(70).unwrap(),
        Percent::try_new(40).unwrap(),
    );
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            600,
            Some(remote),
            &[1, 50], // SetHeadlightBrightness(50)
        )),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let default_status = app.store.prefs.status_brightness;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.lighting.baseline(), Some(remote));
    let expected_override = LcmBrightness::new(
        Percent::try_new(50).unwrap(),
        Percent::try_new(50).unwrap(),
        default_status,
    );
    assert_eq!(app.lighting.brightness(), Some(expected_override));

    // Misses preserve the local override.
    p.reply = None;
    for _ in 0..5 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(app.lighting.baseline(), Some(remote));
        assert_eq!(app.lighting.brightness(), Some(expected_override));
    }
}

#[test]
fn expired_headlights_restart_from_dark_in_either_direction() {
    for erpm in [-500, 500] {
        let mut p = Mock {
            reply: Some(riding_frame(20)),
            ..Mock::default()
        };
        let mut app = App::<lcm_core::PintV, false>::new(&mut p);
        let mut rx = [0; lcm_core::MAX_FRAME];
        for _ in 0..14 {
            app.step(&mut p, &mut rx);
        }
        assert!(p.lights.signed_percent() > 8);
        p.reply = None;
        app.step(&mut p, &mut rx);
        assert_ne!(p.lights, Headlight::OFF);
        for _ in 0..24 {
            app.step(&mut p, &mut rx);
        }
        assert_eq!(p.lights, Headlight::OFF);

        let flags = LcmFlags {
            state: lcm_core::RefloatState::Running,
            footpad: FootpadState::None,
            handtest: false,
        };
        let sample = LcmSample::try_new(
            flags,
            0,
            20,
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
        assert_eq!(p.lights.signed_percent(), if erpm < 0 { -8 } else { 8 });
    }
}
