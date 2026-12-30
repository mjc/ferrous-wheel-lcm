use super::*;

#[test]
fn opaque_refloat_relay_and_raw_outer_payloads_have_no_command_side_effects() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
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
fn ota_frame_is_blocked_without_parked_telemetry_except_bench() {
    let mut control = [0; 24];
    control[..ENTER_OTA_FRAME.len()].copy_from_slice(&ENTER_OTA_FRAME);
    let mut p = Mock {
        reply: Some(control),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    let mut bench = App::<lcm_core::PintV, true>::new(&mut p);
    assert_eq!(
        bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::EnterOta
    );
}
#[test]
fn parked_enter_ota_frame_is_accepted_and_riding_frame_is_rejected() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut parked = App::<lcm_core::PintV, false>::new(&mut p);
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

    // Even bench builds must reject ENTER_OTA_FRAME when fresh telemetry reports riding.
    let mut bench = App::<lcm_core::PintV, true>::new(&mut p);
    p.reply = Some(riding_frame(40));
    assert_eq!(
        bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(frame(
        parse_short_frame(&ENTER_OTA_FRAME).expect("valid OTA control frame"),
    ));
    assert_eq!(
        bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
}

#[test]
fn multi_click_shortcuts_toggle_cycle_mute_menu_and_factory_reset() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);

    click_sequence(&mut app, &mut p, 1);
    assert!(!app.store.prefs.enable_headlights);
    assert_eq!(p.writes.len(), 2);

    let initial_preset = app.store.prefs.headlight_preset;
    click_sequence(&mut app, &mut p, 2);
    assert_eq!(app.store.prefs.headlight_preset, initial_preset.next());
    assert_eq!(
        app.lighting.brightness(),
        Some(LcmBrightness::new(
            app.store.prefs.headlight_preset.percent(),
            app.store.prefs.headlight_preset.percent(),
            app.store.prefs.headlight_preset.percent(),
        ))
    );

    click_sequence(&mut app, &mut p, 3);
    assert!(app.muted);

    click_sequence(&mut app, &mut p, 4);
    assert!(app.menu.is_active());
    // Pressing one footpad while stationary must keep the menu open and edit the value.
    let preset_before = app.store.prefs.headlight_preset;
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Right,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(app.menu.is_active());
    assert_eq!(app.store.prefs.headlight_preset, preset_before.next());
    p.reply = Some(parked_frame());
    click_sequence(&mut app, &mut p, 4);
    assert!(!app.menu.is_active());

    app.store.prefs.enable_beep = false;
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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    click_sequence(&mut app, &mut p, 2); // Full (100%) -> Bright (70%)
    assert_eq!(
        app.store.prefs.headlight_preset,
        lcm_core::prefs::HeadlightPreset::Bright
    );

    // Reboot into a fresh App using persisted EEPROM and Refloat frames with no brightness.
    let mut rebooted = App::<lcm_core::PintV, false>::new(&mut p);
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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let was_enabled = app.store.prefs.enable_headlights;
    click_sequence(&mut app, &mut p, 1);
    assert_eq!(app.store.prefs.enable_headlights, was_enabled);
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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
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
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = false;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    for _ in 0..crate::input::INTER_CLICK_TICKS {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(!app.store.prefs.enable_headlights);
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
fn production_rejects_bench_reboot_and_bench_rejects_repeated_riding_reboots() {
    let bench_reply = frame(parse_short_frame(&BENCH_REBOOT_FRAME).unwrap());
    // Production must reject BENCH_REBOOT_FRAME even while parked.
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut prod = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        prod.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(bench_reply);
    assert_eq!(
        prod.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );

    // Bench build must reject repeated BENCH_REBOOT_FRAME while riding (never ageing out unsafe guard).
    let mut bp = Mock {
        reply: Some(riding_frame(45)),
        ..Mock::default()
    };
    let mut bench = App::<lcm_core::PintV, true>::new(&mut bp);
    assert_eq!(
        bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    bp.reply = Some(bench_reply);
    for _ in 0..2 {
        assert_eq!(
            bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
    // Only a fresh parked sample clears the riding guard.
    bp.reply = Some(parked_frame());
    assert_eq!(
        bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    bp.reply = Some(bench_reply);
    assert_eq!(
        bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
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
        let mut app = App::<lcm_core::Adv2, false>::new(&mut platform);
        let mut rx = [0; lcm_core::MAX_FRAME];
        assert_eq!(app.step(&mut platform, &mut rx), AppAction::Continue);
        let mut corrupted = [0; 24];
        corrupted[..ENTER_OTA_FRAME.len()].copy_from_slice(&ENTER_OTA_FRAME);
        corrupted[index] ^= 1;
        platform.reply = Some(corrupted);
        assert_eq!(app.step(&mut platform, &mut rx), AppAction::Continue);
    }
}
