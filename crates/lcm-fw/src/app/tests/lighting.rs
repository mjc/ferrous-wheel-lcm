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
    let mut app = App::new(&mut p);
    app.store
        .prefs
        .set_flag(Preferences::FLAG_STATUS_LEDS, true);
    app.buzzer.step(
        0,
        app.store.prefs.duty_alert_pct,
        false,
        false,
        Some(ToneId::MuteOn),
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
    let mut app = App::new(&mut p);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.lighting.baseline(), Some(brightness));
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
    assert_eq!(app.lighting.fader_target(), Headlight::OFF);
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
    Display::status_bar_for_percent(
        Percent::try_new(55).unwrap(),
        &parked,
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
    Display::status_bar_for_percent(Percent::try_new(55).unwrap(), &with_pad, &mut expected_pad);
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
    Display::status_bar_with_options(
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

#[test]
fn status_bar_uses_vesc_battery_soc_independent_of_pack_voltage() {
    let prefs = Preferences::defaults();
    let mut p = Mock::default();
    // Same 75.6 V pack voltage renders 100% on 18S or 58% on 20S strictly from VESC SoC.
    let mut parked = safe_telemetry();
    parked.decivolts = lcm_core::Decivolts::try_new(756).unwrap();
    let mut lighting = super::super::lighting::Lighting::new();
    lighting.observe_sample(&parked, Some(Percent::try_new(58).unwrap()));
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            telemetry: Some(&parked),
            prefs: &prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::super::trackers::ChargeState::None,
            flags: super::super::lighting::LIGHT_SAFE,
            phase: 2,
            dt_ms: 76,
        },
    );
    let mut expected = [[0; 3]; lcm_core::anim::BAR_PIXELS];
    Display::status_bar_for_percent(Percent::try_new(58).unwrap(), &parked, &mut expected);
    assert_eq!(p.pixels, expected);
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
fn expired_headlights_restart_from_dark_in_either_direction() {
    for erpm in [-500, 500] {
        let mut p = Mock {
            reply: Some(riding_frame(20)),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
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
        assert_eq!(p.lights.signed_percent(), if erpm < 0 { -2 } else { 2 });
    }
}

#[test]
fn riding_at_speed_with_engaged_footpads_renders_ride_animation() {
    let mut prefs = Preferences::defaults();
    prefs.status_brightness = Percent::MAX;
    prefs.set_animation(AnimSlot::Ride, Effect::Flux);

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
    Animator::new().render_effect(Effect::Flux, 0, 255, &mut expected_flux);

    lighting.observe_battery(Percent::try_new(80).unwrap());
    lighting.observe_sample(&riding, None);
    lighting.render(
        &mut p,
        super::super::lighting::LightingInput {
            telemetry: Some(&riding),
            prefs: &prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::super::trackers::ChargeState::None,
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
    Display::status_bar_with_options(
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
            telemetry: Some(&riding),
            prefs: &prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::super::trackers::ChargeState::None,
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
    Display::status_bar_with_options(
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
            telemetry: Some(&riding),
            prefs: &prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::super::trackers::ChargeState::None,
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
