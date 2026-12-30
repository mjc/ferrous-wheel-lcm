use super::*;

#[test]
fn opaque_refloat_relay_and_raw_outer_payloads_have_no_command_side_effects() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(frame(&[9]));
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );

    // Opaque relay bytes appended to Refloat poll replies are accepted and ignored.
    for relay in [&[9][..], &[10][..], &[1, 50][..]] {
        p.reply = Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            600,
            None,
            relay,
        ));
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
}
#[test]
fn ota_frame_is_blocked_without_parked_telemetry() {
    let mut control = [0; 24];
    control[..ENTER_OTA_FRAME.len()].copy_from_slice(&ENTER_OTA_FRAME);
    let mut p = Mock {
        reply: Some(control),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
}
#[test]
fn parked_enter_ota_frame_is_accepted_and_riding_frame_is_rejected() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut parked = App::new(&mut p);
    assert_eq!(
        parked.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(frame(
        parse_short_frame(&ENTER_OTA_FRAME).expect("valid OTA control frame"),
    ));
    assert_eq!(
        parked.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::EnterOta
    );

    // Must reject ENTER_OTA_FRAME when fresh telemetry reports riding.
    let mut riding = App::new(&mut p);
    p.reply = Some(riding_frame(40));
    assert_eq!(
        riding.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(frame(
        parse_short_frame(&ENTER_OTA_FRAME).expect("valid OTA control frame"),
    ));
    assert_eq!(
        riding.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
}

#[test]
fn multi_click_shortcuts_toggle_cycle_mute_menu_and_factory_reset() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);

    click_sequence(&mut app, &mut p, 1);
    assert!(!app.store.prefs.enable_headlights());
    assert!(!app.store.prefs.enable_status_leds());
    assert_eq!(p.writes.len(), 2);

    let initial_preset = app.store.prefs.headlight_preset;
    click_sequence(&mut app, &mut p, 2);
    assert_eq!(app.store.prefs.headlight_preset, initial_preset.next());
    assert_eq!(
        app.lighting.effective_headlight(Percent::MAX, true),
        app.store.prefs.headlight_preset.percent(),
    );

    click_sequence(&mut app, &mut p, 3);
    assert!(!app.store.prefs.enable_beep());

    click_sequence(&mut app, &mut p, 4);
    assert!(app.menu.is_active());
    // Pressing left footpad while stationary must keep the menu open and edit headlight brightness.
    let hl_before = app.store.prefs.headlight_brightness.get();
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(app.menu.is_active());
    assert_eq!(app.store.prefs.headlight_brightness.get(), hl_before - 5);
    p.reply = Some(parked_frame());
    click_sequence(&mut app, &mut p, 4);
    assert!(!app.menu.is_active());

    app.store.prefs.set_flag(Preferences::FLAG_BEEP, false);
    app.store.prefs.personal_color_hue = 73;
    click_sequence(&mut app, &mut p, 5);
    assert_eq!(app.store.prefs, Preferences::defaults());
    assert!(p.writes.len() >= 2);
    let stored = p.storage.expect("factory defaults flushed");
    for offset in [0, 64] {
        let record = stored[offset..offset + PREFS_BYTES].try_into().unwrap();
        assert_eq!(Preferences::decode(record), Some(Preferences::defaults()));
    }
}

#[test]
fn saved_headlight_preset_survives_reboot_without_remote_brightness() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    click_sequence(&mut app, &mut p, 2); // Full (100%) -> Bright (70%)
    assert_eq!(
        app.store.prefs.headlight_preset,
        lcm_core::prefs::HeadlightPreset::Bright
    );

    // Reboot into a fresh App using persisted EEPROM and Refloat frames with no brightness.
    let mut rebooted = App::new(&mut p);
    let _ = rebooted.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        rebooted.lighting.fader_target(),
        Headlight::forward(lcm_core::prefs::HeadlightPreset::Bright.percent())
    );
}

#[test]
fn disabled_refloat_shows_lock_indicator_and_inhibits_button_shortcut() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::Disabled,
            FootpadState::None,
            0,
            600,
            None,
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let was_enabled = app.store.prefs.enable_headlights();
    click_sequence(&mut app, &mut p, 1);
    assert_eq!(app.store.prefs.enable_headlights(), was_enabled);
    assert!(p.pixels.iter().any(|pixel| *pixel != [0; 3]));
    assert!(
        p.buzz_seen,
        "inhibited click on locked board must trigger LockInhibited chirp"
    );
}

#[test]
fn local_button_override_coexists_with_remote_baseline_until_remote_changes() {
    let remote = LcmBrightness::new(
        Percent::try_new(70).unwrap(),
        Percent::try_new(60).unwrap(),
        Percent::try_new(30).unwrap(),
    );
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            600,
            Some(remote),
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    click_sequence(&mut app, &mut p, 2);
    let local = app.lighting.brightness();
    assert_ne!(local, Some(remote));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.lighting.baseline(), Some(remote));
    assert_eq!(app.lighting.brightness(), local);
    let changed = LcmBrightness::new(
        Percent::try_new(71).unwrap(),
        Percent::try_new(61).unwrap(),
        Percent::try_new(31).unwrap(),
    );
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        600,
        Some(changed),
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.lighting.brightness(), Some(changed));
}

#[test]
fn local_gesture_toggles_headlights_and_opens_menu() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = false;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    for _ in 0..crate::input::INTER_CLICK_TICKS {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(!app.store.prefs.enable_headlights());
    for _ in 0..4 {
        p.button = true;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        p.button = false;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    for _ in 0..crate::input::INTER_CLICK_TICKS {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(app.menu.is_active());
}

#[test]
fn rejects_repeated_riding_ota_frames_until_fresh_parked_sample() {
    let ota_reply = frame(parse_short_frame(&ENTER_OTA_FRAME).unwrap());

    let mut bp = Mock {
        reply: Some(riding_frame(45)),
        ..Mock::default()
    };
    let mut app = App::new(&mut bp);
    assert_eq!(
        app.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    bp.reply = Some(ota_reply);
    for _ in 0..2 {
        assert_eq!(
            app.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
    // Only a fresh parked sample clears the riding guard.
    bp.reply = Some(parked_frame());
    assert_eq!(
        app.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    bp.reply = Some(ota_reply);
    assert_eq!(
        app.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::EnterOta
    );
}

#[test]
fn parked_control_requires_an_exact_frame_including_checksum() {
    for index in 0..ENTER_OTA_FRAME.len() {
        let mut platform = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = App::new(&mut platform);
        let mut rx = [0; lcm_core::MAX_FRAME];
        assert_eq!(app.step(&mut platform, &mut rx), AppAction::Continue);
        let mut corrupted = [0; 24];
        corrupted[..ENTER_OTA_FRAME.len()].copy_from_slice(&ENTER_OTA_FRAME);
        corrupted[index] ^= 1;
        platform.reply = Some(corrupted);
        assert_eq!(app.step(&mut platform, &mut rx), AppAction::Continue);
    }
}

#[test]
fn adv2_external_shutdown_waits_4s_without_dropping_latch_and_recovers() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);

    // ADV2 receives `[36, 202, 0, 1]` external shutdown status frame.
    let ext = frame(&[36, lcm_core::LCM_COMMAND_ID, 0, 1]);
    p.reply = Some(ext);
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(app.bms.is_external_shutdown_active());

    // Never returns Shutdown during the 4,000 ms BMS wait window, and recovers after 4,000 ms.
    p.reply = None;
    for _ in 0..60 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert!(!app.bms.is_external_shutdown_active());
}

#[test]
fn comm_timeout_fault_after_5_misses_and_immediate_fault_kill() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    // Establish VESC alive and arm shutdown hold with released button.
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(!app.telemetry.comm_timeout_fault());

    // Five consecutive missed telemetry polls raise comm_timeout_fault.
    p.reply = None;
    for _ in 0..5 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert!(app.telemetry.comm_timeout_fault());

    // A fresh button press during an active fault triggers immediate kill.
    p.button = true;
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Shutdown);
}

#[test]
fn flywheel_suppresses_headlights_and_duty_buzzer_unless_pads_pressed() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::RunningFlywheel,
            FootpadState::None,
            95,
            600,
            None,
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    for _ in 0..4 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert_eq!(p.lights, Headlight::OFF);
    assert!(!p.buzz_seen, "flywheel must suppress duty buzzer");
    assert!(
        p.pixels.iter().any(|px| *px != [0, 0, 0]),
        "flywheel must drive status bar"
    );

    // Pressing a footpad during flywheel allows headlights.
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::RunningFlywheel,
        FootpadState::Left,
        95,
        600,
        None,
        &[],
    ));
    for _ in 0..10 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert_ne!(p.lights, Headlight::OFF);
}

#[test]
fn self_calibrating_pd2_charge_sense_transitions_to_full_and_survives_factory_reset() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        battery_permille: Some(995),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];

    // Before PD2 is ever seen >= 3.0 V, a low PD2 (e.g. PintV unplugged) must NOT trigger charging.
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(!app.store.prefs.active_low_charge_sense());
    assert_eq!(
        app.charge.state(),
        super::super::trackers::ChargeState::None
    );

    // Seeing PD2 >= 3.0 V physically proves an ADV2 active-low pull-up and persists it.
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: true,
    });
    assert!(app.store.prefs.active_low_charge_sense());
    // Advance to poll 8 (`tick & 8 != 0`), which fetches VESC cmd 51 battery_level (99.5% -> 99% full).
    for _ in 0..7 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert!(app.lighting.battery_soc().is_full());

    // Factory reset preserves the latched hardware capability flag.
    app.reset_preferences();
    assert!(app.store.prefs.active_low_charge_sense());

    // Dropping PD2 < 3.0 V now enters Charging and reaches Full after 2,000 ms dwell.
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert_eq!(
        app.charge.state(),
        super::super::trackers::ChargeState::Charging
    );
    for _ in 0..30 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert_eq!(
        app.charge.state(),
        super::super::trackers::ChargeState::Full
    );
}

#[test]
fn cooperative_1khz_gates_ws2812_on_uart_idle_and_supports_button_menu() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let parked = parked_frame();
    let len = usize::from(parked[1]) + 5;
    let (_, kind) = app.next_poll_request();
    assert_eq!(
        app.observe_frame(kind, Some(&parked[..len]), &mut p),
        AppAction::Continue
    );
    app.lighting.observe_battery(Percent::try_new(80).unwrap());

    // While UART is busy, 25 ms WS2812 renders must defer until a UartIdle witness is passed.
    p.pixels = [[0; 3]; 10];
    for _ in 0..30 {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    assert_eq!(
        p.pixels, [[0; 3]; 10],
        "WS2812 must stay deferred while UART busy"
    );
    assert_eq!(
        app.tick_1ms(&mut p, Some(crate::uart::UartIdle::simulated())),
        AppAction::Continue
    );
    assert!(
        p.pixels.iter().any(|px| *px != [0, 0, 0]),
        "WS2812 must flush immediately once UART returns idle"
    );
}
