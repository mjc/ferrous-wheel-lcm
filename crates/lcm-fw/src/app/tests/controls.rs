use super::*;

#[test]
fn selective_polls_share_bytes_but_keep_distinct_reply_tags() {
    use crate::uart::UartRequest;
    let fallback = Exchange::Poll(PollRequest::Telemetry(UniversalRequest::VescValues));
    let battery = Exchange::Poll(PollRequest::Battery);
    assert_eq!(
        fallback.frame(),
        Some(&VALUES_SETUP_SELECTIVE_REQUEST_FRAME[..])
    );
    assert_eq!(fallback.frame(), battery.frame());
    assert_eq!(fallback.kind(), PollKind::Telemetry);
    assert_eq!(battery.kind(), PollKind::Battery);
    assert_eq!(Exchange::SettingsReply.frame(), None);
    assert_eq!(Exchange::SettingsReply.kind(), PollKind::SettingsReply);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn opaque_refloat_relay_and_raw_outer_payloads_have_no_command_side_effects(
        raw_payload in prop_oneof![Just(std::vec![9]), prop::collection::vec(any::<u8>(), 0..=16usize)],
        relay in prop_oneof![
            1 => Just(std::vec![9]), 1 => Just(std::vec![10]), 1 => Just(std::vec![1, 50]),
            4 => prop::collection::vec(any::<u8>(), 0..=4usize),
        ],
        state in arb_refloat_state(),
        pads in arb_footpad(),
    ) {
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
        let initial_prefs = app.store.prefs;
        prop_assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );

        // Exclude intentional control frames (ENTER_OTA, external shutdown, settings prefix).
        let is_control = lcm_core::is_external_shutdown_payload(&raw_payload)
            || (raw_payload.len() == lcm_protocol::settings::REQUEST_PAYLOAD_LEN
                && raw_payload[..5] == lcm_protocol::settings::FRAME_PREFIX)
            || parse_short_frame(&ENTER_OTA_FRAME) == Some(raw_payload.as_slice());
        if !is_control && !raw_payload.is_empty() {
            p.reply = Some(frame(&raw_payload));
            prop_assert_eq!(
                app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
                AppAction::Continue
            );
            prop_assert!(!app.bms.is_external_shutdown_active());
            prop_assert!(app.pending_settings.is_none());
            prop_assert_eq!(app.store.prefs, initial_prefs);
        }

        // Opaque relay bytes appended to Refloat poll replies are accepted and ignored.
        p.reply = Some(refloat_frame(state, pads, 0, 600, None, &relay));
        prop_assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        prop_assert!(!app.bms.is_external_shutdown_active());
        prop_assert!(app.pending_settings.is_none());
        prop_assert_eq!(app.store.prefs, initial_prefs);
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
fn multi_click_slots_toggle_brightness_mute_bar_duty_and_idle() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);

    // The click window closes before the 2 s EEPROM debounce begins.
    click_sequence(&mut app, &mut p, 1);
    assert!(!app.store.prefs.enable_headlights());
    assert!(!app.store.prefs.enable_status_leds());
    assert_eq!(p.writes.len(), 0, "EEPROM flush must debounce for 2 s");
    flush_debounce(&mut app, &mut p);
    assert_eq!(p.writes.len(), 2);

    // 3x enters settings without switching the lights back on.
    let lights_before = app.store.prefs.enable_headlights();
    click_sequence(&mut app, &mut p, 3);
    assert_eq!(app.store.prefs.enable_headlights(), lights_before);
    assert_eq!(app.menu.active_slot(), Some(SettingSlot::Brightness));
    // Left pad steps brightness down Full (100%) -> Bright (70%).
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        app.store.prefs.headlight_preset,
        lcm_core::prefs::HeadlightPreset::Bright
    );
    assert_eq!(
        app.lighting.effective_headlight(Percent::MAX, true),
        lcm_core::prefs::HeadlightPreset::Bright.percent(),
    );
    // Both pads immediately exit any open slot.
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Both,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(!app.menu.is_active());

    // Double-click changes sound alone.
    p.reply = Some(parked_frame());
    click_sequence(&mut app, &mut p, 2);
    assert_eq!(app.store.prefs.enable_headlights(), lights_before);
    assert!(!app.store.prefs.enable_beep());
    assert!(!app.menu.is_active());

    // Three clicks open brightness, the next advances to effects.
    let mute_before = app.store.prefs.enable_beep();
    click_sequence(&mut app, &mut p, 4);
    assert_eq!(app.store.prefs.enable_beep(), mute_before);
    assert_eq!(app.menu.active_slot(), Some(SettingSlot::BarLook));

    // Each click while open steps BarLook -> DutyAlarm -> IdleTimeout -> Closed.
    click_sequence(&mut app, &mut p, 1);
    assert_eq!(app.menu.active_slot(), Some(SettingSlot::DutyAlarm));
    // Right pad steps duty alarm 70% -> 80% (step twice in case the first lands on a slow poll slot).
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Right,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.store.prefs.duty_alert_pct.get(), 80);
    p.reply = Some(parked_frame());
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    click_sequence(&mut app, &mut p, 1);
    assert_eq!(app.menu.active_slot(), Some(SettingSlot::IdleTimeout));
    // Left pad turns idle timeout off explicitly.
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(!app.store.prefs.idle_timeout_enabled());
    p.reply = Some(parked_frame());
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    click_sequence(&mut app, &mut p, 1);
    assert!(!app.menu.is_active());

    // Debounced flush writes both mirrored copies.
    flush_debounce(&mut app, &mut p);
    let stored = p.storage.expect("edited prefs flushed");
    for offset in [0, 64] {
        let record = stored[offset..offset + PREFS_BYTES].try_into().unwrap();
        assert_eq!(Preferences::decode(record), Some(app.store.prefs));
    }
}

#[test]
fn saved_headlight_preset_survives_reboot_without_remote_brightness() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    click_sequence(&mut app, &mut p, 3); // Open Brightness slot
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]); // Full (100%) -> Bright (70%)
    p.reply = Some(parked_frame());
    flush_debounce(&mut app, &mut p);
    assert_eq!(
        app.store.prefs.headlight_preset,
        lcm_core::prefs::HeadlightPreset::Bright
    );

    // Reboot into a fresh App using persisted EEPROM and Refloat frames with no brightness.
    let mut rebooted = App::new(&mut p);
    let expected = Headlight::forward(lcm_core::prefs::HeadlightPreset::Bright.percent());
    for _ in 0..200 {
        let _ = rebooted.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        if p.lights == expected {
            break;
        }
    }
    assert_eq!(
        p.lights, expected,
        "persisted headlight setting reaches output"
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
fn disabled_refloat_footpad_touch_sounds_alarm_even_when_muted() {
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
    app.store.prefs.apply_sound_enabled(false);
    // Clear the 5 ms BootDisarmed button debounce before checking idle lock silence.
    for _ in 0..crate::input::DEBOUNCE_MS {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    p.buzz_seen = false;
    step_continue(&mut app, &mut p);
    assert!(
        !p.buzz_seen,
        "locked board with clear pads must stay silent"
    );

    // Touching either pad while locked sounds the alarm continuously, overriding mute.
    for pad in [FootpadState::Left, FootpadState::Right, FootpadState::Both] {
        p.buzz_seen = false;
        p.reply = Some(refloat_frame(
            lcm_core::RefloatState::Disabled,
            pad,
            0,
            600,
            None,
            &[],
        ));
        step_continue(&mut app, &mut p);
        assert!(
            p.buzz_seen,
            "footpad {pad:?} while locked must sound alarm even when muted"
        );
        assert!(p.buzz, "lock alarm must stay asserted while pad is held");
        assert!(p.pixels.iter().any(|pixel| *pixel != [0; 3]));
        assert!(!app.menu.is_active());
    }

    // Releasing footpads silences the lock alarm.
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::Disabled,
        FootpadState::None,
        0,
        600,
        None,
        &[],
    ));
    step_continue(&mut app, &mut p);
    assert!(
        !p.buzz,
        "releasing pads while locked must silence the alarm"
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
    click_sequence(&mut app, &mut p, 3);
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        Some(remote),
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        600,
        Some(remote),
        &[],
    ));
    let saved_st = Percent::try_new(20).unwrap();
    let local_hl = app.lighting.effective_headlight(Percent::MAX, true);
    assert_eq!(local_hl, lcm_core::prefs::HeadlightPreset::Bright.percent());
    assert_ne!(local_hl, remote.idle());
    assert_eq!(app.lighting.effective_status(saved_st), saved_st);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        app.lighting.effective_headlight(Percent::MAX, true),
        local_hl
    );
    assert_eq!(app.lighting.effective_status(saved_st), saved_st);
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
    assert_eq!(
        app.lighting.effective_headlight(Percent::MAX, false),
        changed.riding()
    );
    assert_eq!(
        app.lighting.effective_headlight(Percent::MAX, true),
        changed.idle()
    );
    assert_eq!(app.lighting.effective_status(saved_st), changed.status());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn menu_clicks_are_immediate_at_any_pace_and_never_toggle_shortcuts(
        gaps in prop::array::uniform4(0usize..=45),
    ) {
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
        let mut rx = [0; lcm_core::MAX_FRAME];
        app.step(&mut p, &mut rx);
        let prefs = app.store.prefs;
        for (i, expected) in [
            None,
            None,
            Some(SettingSlot::Brightness),
            Some(SettingSlot::BarLook),
            Some(SettingSlot::DutyAlarm),
            Some(SettingSlot::IdleTimeout),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            if i > 2 {
                for _ in 0..gaps[i - 3] {
                    app.step(&mut p, &mut rx);
                }
            }
            p.button = true;
            app.step(&mut p, &mut rx);
            p.button = false;
            app.step(&mut p, &mut rx);
            prop_assert_eq!(app.store.prefs, prefs, "click {} with gaps {:?}", i + 1, gaps);
            prop_assert_eq!(app.menu.active_slot(), expected);
            if expected.is_some() {
                let mut marker = [[0; 3]; 10];
                marker[i - 2] = [0, 200, 200];
                prop_assert_eq!(p.pixels, marker);
            }
        }
        flush_debounce(&mut app, &mut p);
        prop_assert_eq!(app.store.prefs, prefs);
        prop_assert!(p.writes.is_empty());
    }
}

#[test]
fn both_pads_on_click_release_override_menu_entry_and_advance() {
    for already_open in [false, true] {
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
        let mut rx = [0; lcm_core::MAX_FRAME];
        app.step(&mut p, &mut rx);
        if already_open {
            app.menu.open(SettingSlot::Brightness, FootpadState::None);
        } else {
            for pressed in [true, false, true, false] {
                p.button = pressed;
                app.step(&mut p, &mut rx);
            }
        }
        p.button = true;
        app.step(&mut p, &mut rx);
        p.button = false;
        p.reply = Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::Both,
            0,
            600,
            None,
            &[],
        ));
        app.step(&mut p, &mut rx);
        assert_eq!(
            app.telemetry.fresh_input().control_pads(),
            Some(FootpadState::Both)
        );
        assert!(!app.menu.is_active());
        assert_eq!(
            app.button.has_clicks(),
            already_open,
            "the 1 kHz path keeps a click queued only when advancing an open menu"
        );
    }
}

#[test]
fn starting_a_click_before_menu_timeout_keeps_it_in_the_menu() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    app.step(&mut p, &mut rx);
    app.menu.open(SettingSlot::Brightness, FootpadState::None);
    app.menu.update(
        &mut app.store.prefs,
        Some(FootpadState::None),
        crate::menu::SLOT_TIMEOUT_MS - 30,
    );
    p.button = true;
    app.step(&mut p, &mut rx);
    p.button = false;
    app.step(&mut p, &mut rx);
    assert_eq!(app.menu.active_slot(), Some(SettingSlot::BarLook));
}

#[test]
fn movement_cancels_a_pending_shortcut_even_if_the_board_stops_again() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    for pressed in [false, true, false] {
        p.button = pressed;
        app.step(&mut p, &mut rx);
    }
    p.reply = Some(riding_frame(20));
    app.step(&mut p, &mut rx);
    p.reply = Some(parked_frame());
    flush_debounce(&mut app, &mut p);
    assert!(app.store.prefs.enable_headlights());
    assert!(p.writes.is_empty());
}

#[test]
fn setting_marker_gives_way_to_value_and_immediately_yields_to_edits() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    click_sequence(&mut app, &mut p, 3);
    assert_eq!(p.pixels[0], [0, 200, 200]);
    for _ in 0..8 {
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(p.pixels, [[200; 3]; 10]);
    for count in [7, 4, 2] {
        for pads in [FootpadState::Left, FootpadState::None] {
            p.reply = Some(refloat_frame(
                lcm_core::RefloatState::FaultStartup,
                pads,
                0,
                600,
                None,
                &[],
            ));
            // A slow poll can fall on the first tick.
            for _ in 0..2 {
                app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            }
        }
        let mut expected = [[0; 3]; 10];
        expected[..count].fill([200; 3]);
        assert_eq!(p.pixels, expected);
    }
    click_sequence(&mut app, &mut p, 2);
    assert_eq!(p.pixels[2], [0, 200, 200]);
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Right,
        0,
        600,
        None,
        &[],
    ));
    for _ in 0..2 {
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(p.pixels[..8], [[255, 0, 0]; 8]);
    assert_eq!(p.pixels[8..], [[0; 3]; 2]);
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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn parked_control_requires_an_exact_frame_including_checksum(
        index in 0usize..ENTER_OTA_FRAME.len(),
        mask in 1u8..=u8::MAX,
    ) {
        let mut platform = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = App::new(&mut platform);
        let mut rx = [0; lcm_core::MAX_FRAME];
        prop_assert_eq!(app.step(&mut platform, &mut rx), AppAction::Continue);
        let mut corrupted = [0u8; ENTER_OTA_FRAME.len()];
        corrupted.copy_from_slice(&ENTER_OTA_FRAME);
        corrupted[index] ^= mask;
        let kind = app.next_poll_request().kind();
        prop_assert_eq!(
            app.observe_frame(kind, Some(&corrupted), &mut platform),
            AppAction::Continue
        );
    }

    #[test]
    fn ota_requires_fresh_stationary_clear_pads_across_sequences(
        events in prop::collection::vec(
            prop_oneof![
                Just(0u8), // parked Refloat
                Just(1u8), // riding Refloat
                Just(2u8), // charging Refloat
                Just(3u8), // disabled Refloat
                Just(4u8), // left pad Refloat
                Just(5u8), // handtest Refloat
                Just(6u8), // missing reply
                Just(7u8), // corrupt frame
                Just(8u8), // stationary VESC (clear ADC)
                Just(9u8), // stationary VESC (left ADC)
            ],
            1..=25,
        ),
    ) {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        let vesc_still = vesc_selective_frame(600, 720);

        for ev in events {
            let kind = loop {
                let k = app.next_poll_request().kind();
                if k == PollKind::Telemetry {
                    break k;
                }
            };
            let action = match ev {
                0 => {
                    let f = parked_frame();
                    app.observe_frame(kind, Some(&f[..usize::from(f[1]) + 5]), &mut p)
                }
                1 => {
                    let f = riding_frame(30);
                    app.observe_frame(kind, Some(&f[..usize::from(f[1]) + 5]), &mut p)
                }
                2 => {
                    let f = refloat_frame(lcm_core::RefloatState::Charging, FootpadState::None, 0, 600, None, &[]);
                    app.observe_frame(kind, Some(&f[..usize::from(f[1]) + 5]), &mut p)
                }
                3 => {
                    let f = refloat_frame(lcm_core::RefloatState::Disabled, FootpadState::None, 0, 600, None, &[]);
                    app.observe_frame(kind, Some(&f[..usize::from(f[1]) + 5]), &mut p)
                }
                4 => {
                    let f = refloat_frame(lcm_core::RefloatState::FaultStartup, FootpadState::Left, 0, 600, None, &[]);
                    app.observe_frame(kind, Some(&f[..usize::from(f[1]) + 5]), &mut p)
                }
                5 => {
                    let mut payload = [0u8; 12];
                    payload[0] = 36;
                    payload[1] = 101;
                    payload[2] = 24;
                    payload[3] = (lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f) | 0x80;
                    let v = 600i16.to_be_bytes();
                    payload[10] = v[0];
                    payload[11] = v[1];
                    let f = frame(&payload);
                    app.observe_frame(kind, Some(&f[..usize::from(f[1]) + 5]), &mut p)
                }
                6 => app.observe_frame(kind, None, &mut p),
                7 => {
                    let f = frame(&[0xff, 0xaa]);
                    app.observe_frame(kind, Some(&f[..usize::from(f[1]) + 5]), &mut p)
                }
                8 => {
                    app.observe_adc(AdcState::default());
                    app.observe_frame(kind, Some(&vesc_still), &mut p)
                }
                _ => {
                    app.observe_adc(AdcState {
                        footpads: FootpadState::Left,
                        pd2_high: false,
                    });
                    app.observe_frame(kind, Some(&vesc_still), &mut p)
                }
            };
            prop_assert_eq!(action, AppAction::Continue);

            let expected_ota = app.telemetry.allows_enter_ota();
            let ota_action = app.observe_frame(PollKind::Telemetry, Some(&ENTER_OTA_FRAME), &mut p);
            prop_assert_eq!(
                ota_action == AppAction::EnterOta,
                expected_ota,
                "event {} produced mismatching OTA gate decision",
                ev
            );
        }
    }

    #[test]
    fn button_menu_lock_and_motion_sequence_preserves_safety_invariants(
        steps in prop::collection::vec(
            (any::<bool>(), arb_refloat_state(), arb_footpad(), 0i8..=80i8, any::<bool>()),
            1..=35,
        ),
    ) {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        let mut rx = [0; lcm_core::MAX_FRAME];

        for (pressed, state, pads, duty, handtest) in steps {
            let mut payload = [0u8; 12];
            payload[0] = 36;
            payload[1] = 101;
            payload[2] = 24;
            payload[3] = (state.as_u8() & 0x0f)
                | ((pads.id() & 0x03) << 4)
                | if handtest { 0x80 } else { 0 };
            payload[5] = u8::try_from(duty).unwrap();
            let v = 600i16.to_be_bytes();
            payload[10] = v[0];
            payload[11] = v[1];
            p.reply = Some(frame(&payload));
            p.button = pressed;
            let prefs_before = app.store.prefs;
            let action = app.step(&mut p, &mut rx);
            if action != AppAction::Continue {
                break;
            }
            let input = app.telemetry.fresh_input();
            if input.locked() {
                prop_assert!(!app.menu.is_active());
                prop_assert_eq!(app.store.prefs, prefs_before);
            } else if input.control_pads().is_none()
                // Battery and IMU polls do not consume the generated pad sample.
                || app.telemetry.current_ref().is_some_and(|t| t.pads == FootpadState::Both)
            {
                prop_assert!(!app.menu.is_active());
            }
        }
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
fn comm_timeout_requires_a_deliberate_hold_after_a_parked_reply() {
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

    // A tap in the magenta state must not cut power. A deliberate hold still works.
    p.button = true;
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    p.button = false;
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    p.button = true;
    for _ in 0..30 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert!((0..6).any(|_| app.step(&mut p, &mut rx) == AppAction::Shutdown));
}

#[test]
fn comm_timeout_after_riding_never_bypasses_shutdown_guard() {
    let mut p = Mock {
        reply: Some(riding_frame(20)),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    // Establish riding telemetry (sets sticky riding guard).
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(!app.telemetry.allows_fault_kill());

    // Lose UART comms for 5+ polls so comm_timeout_fault activates.
    p.reply = None;
    for _ in 0..5 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert!(app.telemetry.comm_timeout_fault());

    // Bumping the power button while riding guard is active must NOT cut power.
    p.button = true;
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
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

    // Before PD2 is ever seen >= 2.5 V, a low PD2 (e.g. PintV unplugged) must NOT trigger charging.
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(!app.store.prefs.active_low_charge_sense());
    assert_eq!(app.charge.state(), super::super::charge::ChargeState::None);

    // A PD2 >= 2.5 V reading is treated as evidence of an ADV2 active-low pull-up and persists it.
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

    // Resetting preferences preserves the latched hardware capability flag.
    app.store
        .prefs
        .reset_to_defaults(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE);
    assert!(app.store.prefs.active_low_charge_sense());

    // Dropping PD2 < 2.5 V now enters Charging and reaches Full after 2,000 ms dwell.
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert_eq!(
        app.charge.state(),
        super::super::charge::ChargeState::Charging
    );
    for _ in 0..30 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert_eq!(app.charge.state(), super::super::charge::ChargeState::Full);
}

#[test]
fn cooperative_1khz_gates_ws2812_on_uart_idle_and_supports_button_menu() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let parked = parked_frame();
    let len = usize::from(parked[1]) + 5;
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&parked[..len]), &mut p),
        AppAction::Continue
    );
    app.lighting.observe_battery(Percent::try_new(80).unwrap());

    // While UART is busy, 4 ms WS2812 renders must defer until a UartIdle witness is passed.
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

#[test]
fn cooperative_1khz_refreshes_ws2812_at_250hz_and_paces_animation_phase() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    app.store.prefs.animations = [lcm_core::anim::Effect::RainbowBar; 5];
    let parked = parked_frame();
    let len = usize::from(parked[1]) + 5;
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&parked[..len]), &mut p),
        AppAction::Continue
    );
    // Skip boot animation so we directly observe the Idle animation effect.
    app.lighting
        .set_preview_effect(Some(lcm_core::anim::Effect::RainbowBar));

    let mut refresh_ticks = Vec::new();
    let mut frames = Vec::new();
    let mut app_phases = Vec::new();
    for ms in 0..28u32 {
        let before = p.pixel_writes;
        assert_eq!(
            app.tick_1ms(&mut p, Some(crate::uart::UartIdle::simulated())),
            AppAction::Continue
        );
        if p.pixel_writes != before {
            refresh_ticks.push(ms);
            frames.push(p.pixels);
            app_phases.push(app.phase);
        }
    }
    assert_eq!(refresh_ticks, [0, 4, 8, 12, 16, 20, 24]);
    // Animator advances every 2 refreshes (8 ms / 125 Hz) on Divider<2>::new().
    assert_ne!(frames[1], frames[0]);
    assert_eq!(frames[2], frames[1]);
    assert_ne!(frames[3], frames[2]);
    assert_eq!(frames[4], frames[3]);
    assert_ne!(frames[5], frames[4]);
    assert_eq!(frames[6], frames[5]);
    // App::phase overlays/blinks stay paced every 3 Animator steps (24 ms / ~41.7 Hz).
    assert_eq!(app_phases, [0, 0, 0, 0, 0, 1, 1]);
}

#[test]
fn generic_vesc_stationary_supports_local_controls_and_guarded_ota() {
    let mut p = Mock {
        reply: None,
        battery_permille: Some(720),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    // Trigger fallback to generic VESC selective telemetry (cmd 51), 0 ERPM / 0 A.
    for _ in 0..8 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    let vesc_still = vesc_selective_frame(600, 720);
    // Feed directly via observe_frame so the full 25-byte cmd 51 frame is parsed cleanly.
    let kind = app.next_poll_request().kind();
    assert_eq!(kind, PollKind::Telemetry);
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_still), &mut p),
        AppAction::Continue
    );
    assert!(app.telemetry.fresh_input().control_pads().is_some());
    assert!(
        app.telemetry.allows_enter_ota(),
        "0-ERPM / <=1 A generic VESC with clear ADC pads allows OTA entry"
    );

    // Pressing a local ADC footpad keeps controls open but blocks OTA entry.
    app.observe_adc(AdcState {
        footpads: FootpadState::Left,
        pd2_high: false,
    });
    let kind = app.next_poll_request().kind();
    assert_eq!(kind, PollKind::Telemetry);
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_still), &mut p),
        AppAction::Continue
    );
    assert!(app.telemetry.fresh_input().control_pads().is_some());
    assert!(
        !app.telemetry.allows_enter_ota(),
        "active local ADC footpad must block VESC OTA entry"
    );
    app.observe_adc(AdcState::default());

    // Clicking power button toggles lights in standalone VESC mode.
    for _ in 0..5 {
        let _ = app.tick_1ms(&mut p, None);
    }
    p.button = true;
    for _ in 0..5 {
        let _ = app.tick_1ms(&mut p, None);
    }
    p.button = false;
    for _ in 0..5 {
        let _ = app.tick_1ms(&mut p, None);
    }
    assert!(app.store.prefs.enable_headlights());
    for _ in 0..=crate::input::INTER_CLICK_MS {
        let _ = app.tick_1ms(&mut p, None);
    }
    assert!(!app.store.prefs.enable_headlights());
}

#[test]
fn adc_channel_timeouts_preserve_last_valid_footpads_and_pd2_state() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];

    // Persisted active-low charge sense must NOT enter Charging if PD2 timed out at boot.
    app.store
        .prefs
        .set_flag(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE, true);
    app.observe_adc_sample(Some(FootpadState::None), None);
    for _ in 0..25 {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    assert_eq!(app.charge.state(), super::super::charge::ChargeState::None);

    // Valid high PD2 + Left footpad.
    app.observe_adc_sample(Some(FootpadState::Left), Some(true));

    // A transient timeout on PD2 keeps it high (not charging), while a valid footpad update still applies.
    app.observe_adc_sample(Some(FootpadState::Right), None);
    for _ in 0..25 {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    assert_eq!(app.charge.state(), super::super::charge::ChargeState::None);
    assert_eq!(app.adc_footpads, FootpadState::Right);

    // Enter VESC fallback and verify a footpad timeout does NOT spoof clear pads / allow OTA.
    for _ in 0..8 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    let vesc_still = vesc_selective_frame(600, 720);
    app.observe_adc_sample(None, Some(true));
    let kind = loop {
        let kind = app.next_poll_request().kind();
        if kind == PollKind::Telemetry {
            break kind;
        }
    };
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_still), &mut p),
        AppAction::Continue
    );
    assert_eq!(app.telemetry.fresh_input().pads(), FootpadState::Right);
    assert!(!app.telemetry.allows_enter_ota());
    assert!(!app.telemetry.fresh_input().allows_parked_display());

    // An explicit low PD2 reading still triggers Charging normally.
    app.observe_adc_sample(Some(FootpadState::None), Some(false));
    for _ in 0..25 {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    assert_eq!(
        app.charge.state(),
        super::super::charge::ChargeState::Charging
    );
}

#[test]
fn enter_ota_is_blocked_by_stale_active_moving_or_faulty_intermediate_updates() {
    let selective_frame = |erpm: i32, current_ca: i32, duty_pm: i16, fault: u8| {
        let mut payload = [0u8; 20];
        payload[0] = vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE;
        payload[1..5].copy_from_slice(&lcm_core::VALUES_SETUP_SELECTIVE_MASK.to_be_bytes());
        payload[5..9].copy_from_slice(&current_ca.to_be_bytes());
        payload[9..11].copy_from_slice(&duty_pm.to_be_bytes());
        payload[11..15].copy_from_slice(&erpm.to_be_bytes());
        payload[15..17].copy_from_slice(&600i16.to_be_bytes());
        payload[17..19].copy_from_slice(&720i16.to_be_bytes());
        payload[19] = fault;
        let mut out = [0u8; 25];
        out[2..22].copy_from_slice(&payload);
        assert!(seal_short_frame(&mut out));
        out
    };
    let ota = ENTER_OTA_FRAME;
    let parked_raw = parked_frame();
    let parked = &parked_raw[..usize::from(parked_raw[1]) + 5];

    // Battery poll reporting motion, duty, current, or fault revokes ENTER_OTA until parked telemetry returns.
    for (erpm, current_ca, duty_pm, fault) in
        [(120, 0, 0, 0), (0, 0, 15, 0), (0, 150, 0, 0), (0, 0, 0, 4)]
    {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        assert_eq!(app.next_poll_request().kind(), PollKind::Telemetry);
        assert_eq!(
            app.observe_frame(PollKind::Telemetry, Some(parked), &mut p),
            AppAction::Continue
        );
        assert!(app.telemetry.allows_enter_ota());
        let bad_batt = selective_frame(erpm, current_ca, duty_pm, fault);
        assert_eq!(
            app.observe_frame(PollKind::Battery, Some(&bad_batt), &mut p),
            AppAction::Continue
        );
        assert!(!app.telemetry.allows_enter_ota());
        assert_eq!(
            app.observe_frame(PollKind::Telemetry, Some(&ota), &mut p),
            AppAction::Continue,
            "ENTER_OTA must be rejected after battery poll erpm={erpm} current={current_ca} duty={duty_pm} fault={fault}"
        );
    }

    // Parked Refloat + stationary fault-free battery poll still enters OTA normally.
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    assert_eq!(app.next_poll_request().kind(), PollKind::Telemetry);
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(parked), &mut p),
        AppAction::Continue
    );
    assert!(app.telemetry.allows_enter_ota());
    let ok_batt = selective_frame(0, 0, 0, 0);
    assert_eq!(
        app.observe_frame(PollKind::Battery, Some(&ok_batt), &mut p),
        AppAction::Continue
    );
    assert!(app.telemetry.allows_enter_ota());
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(&ota), &mut p),
        AppAction::EnterOta
    );

    // Active Refloat footpad and missed (stale) telemetry poll block ENTER_OTA.
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let pad_raw = refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    );
    let pad_frame = &pad_raw[..usize::from(pad_raw[1]) + 5];
    assert_eq!(app.next_poll_request().kind(), PollKind::Telemetry);
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(pad_frame), &mut p),
        AppAction::Continue
    );
    assert!(!app.telemetry.allows_enter_ota());
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(&ota), &mut p),
        AppAction::Continue
    );
    assert_eq!(app.next_poll_request().kind(), PollKind::Telemetry);
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(parked), &mut p),
        AppAction::Continue
    );
    assert!(app.telemetry.allows_enter_ota());
    assert_eq!(app.next_poll_request().kind(), PollKind::Telemetry);
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, None, &mut p),
        AppAction::Continue
    );
    assert!(!app.telemetry.allows_enter_ota());
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(&ota), &mut p),
        AppAction::Continue
    );

    // VESC fallback: observe_adc / observe_adc_sample revokes ENTER_OTA before the next cmd 51 poll,
    // clearing ADC does not re-grant until a fresh parked cmd 51 arrives, and a footpad timeout
    // preserves the prior clear state.
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    for _ in 0..8 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    let vesc_still = vesc_selective_frame(600, 720);
    let kind = loop {
        let kind = app.next_poll_request().kind();
        if kind == PollKind::Telemetry {
            break kind;
        }
    };
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_still), &mut p),
        AppAction::Continue
    );
    assert!(app.telemetry.allows_enter_ota());

    app.observe_adc(AdcState {
        footpads: FootpadState::Left,
        pd2_high: false,
    });
    assert!(!app.telemetry.allows_enter_ota());
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(&ota), &mut p),
        AppAction::Continue
    );

    // Clearing ADC alone must not re-grant without a fresh parked cmd 51 sample.
    app.observe_adc(AdcState::default());
    assert!(!app.telemetry.allows_enter_ota());
    let kind = loop {
        let kind = app.next_poll_request().kind();
        if kind == PollKind::Telemetry {
            break kind;
        }
    };
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_still), &mut p),
        AppAction::Continue
    );
    assert!(app.telemetry.allows_enter_ota());

    // observe_adc_sample with timed-out footpad channel preserves prior clear state.
    app.observe_adc_sample(None, Some(true));
    assert!(app.telemetry.allows_enter_ota());

    // observe_adc_sample with active footpad revokes ENTER_OTA immediately.
    app.observe_adc_sample(Some(FootpadState::Right), None);
    assert!(!app.telemetry.allows_enter_ota());
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(&ota), &mut p),
        AppAction::Continue
    );
}
