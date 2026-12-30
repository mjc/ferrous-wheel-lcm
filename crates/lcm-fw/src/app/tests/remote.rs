use super::*;

fn send_settings_req(
    app: &mut App,
    p: &mut Mock,
    seq: u8,
    action: lcm_protocol::settings::SettingsAction,
) -> lcm_protocol::settings::SettingsResponse {
    use lcm_protocol::settings;
    let mut req_frame = [0u8; settings::REQUEST_FRAME_LEN];
    assert!(settings::encode_request_into(
        settings::SettingsRequest { seq, action },
        &mut req_frame
    ));
    let (_, kind) = app.next_poll_request();
    assert_eq!(
        app.observe_frame(kind, Some(&req_frame), p),
        AppAction::Continue
    );
    let mut resp_frame = [0u8; settings::RESPONSE_FRAME_LEN];
    let len = app
        .take_settings_reply_into(&mut resp_frame)
        .expect("settings reply queued");
    assert_eq!(len, settings::RESPONSE_FRAME_LEN);
    let payload = parse_short_frame(&resp_frame[..len]).expect("valid reply frame");
    settings::decode_response_payload(payload).expect("valid settings response")
}

#[test]
fn remote_settings_reads_edits_preserves_invariants_and_persists() {
    use lcm_protocol::settings::{self, SettingsAction, SettingsStatus};

    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    // Customize unrelated prefs to verify they survive remote edits intact.
    app.store.prefs.status_brightness = Percent::try_new(35).unwrap();
    app.store.prefs.personal_color_hue = 142;
    app.store.prefs.set_animation(AnimSlot::Boot, Effect::Wave);
    app.store.prefs.set_animation(AnimSlot::Doze, Effect::Comet);
    app.store
        .prefs
        .set_animation(AnimSlot::Shutdown, Effect::Sparkle);
    app.store
        .prefs
        .set_flag(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE, true);
    app.store.mark_dirty();
    assert!(app.store.flush_now(&mut p));
    p.writes.clear();

    // Prime fresh parked telemetry.
    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);

    // GET reads without mutating or writing EEPROM.
    let get = send_settings_req(&mut app, &mut p, 1, SettingsAction::Get);
    assert_eq!(get.seq, 1);
    assert_eq!(get.status, SettingsStatus::Ok);
    assert_ne!(get.snapshot.guard_flags & settings::GUARD_CAN_WRITE, 0);
    assert_ne!(get.snapshot.guard_flags & settings::GUARD_PREFS_SAVED, 0);
    assert_eq!(get.snapshot.headlight_preset, 0);
    assert_eq!(get.snapshot.headlight_brightness, 100);
    assert_eq!(get.snapshot.idle_effect, Effect::Battery.id());
    assert_eq!(get.snapshot.ride_effect, Effect::Rainbow.id());
    assert_eq!(get.snapshot.duty_alert_pct, 70);
    assert!(p.writes.is_empty());

    // Brightness -> Medium (preset 2 = 40%).
    let r = send_settings_req(&mut app, &mut p, 2, SettingsAction::SetBrightness(2));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.headlight_preset, 2);
    assert_eq!(r.snapshot.headlight_brightness, 40);
    assert_eq!(
        app.lighting.effective_headlight(Percent::MAX, true),
        Percent::try_new(40).unwrap()
    );
    assert_eq!(p.writes.len(), 2);

    // Bar effect -> Off clears FLAG_STATUS_LEDS, then -> Battery restores Ride=Rainbow & FLAG_STATUS_LEDS.
    let r = send_settings_req(
        &mut app,
        &mut p,
        3,
        SettingsAction::SetBarEffect(Effect::Off.id()),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.idle_effect, Effect::Off.id());
    assert_eq!(r.snapshot.ride_effect, Effect::Off.id());
    assert_eq!(r.snapshot.pref_flags & settings::PREF_STATUS_LEDS, 0);
    let r = send_settings_req(
        &mut app,
        &mut p,
        4,
        SettingsAction::SetBarEffect(Effect::Battery.id()),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.idle_effect, Effect::Battery.id());
    assert_eq!(r.snapshot.ride_effect, Effect::Rainbow.id());
    assert_ne!(r.snapshot.pref_flags & settings::PREF_STATUS_LEDS, 0);

    // Duty alarm -> 90% keeps duty alerts enabled.
    let r = send_settings_req(&mut app, &mut p, 5, SettingsAction::SetDutyAlarm(90));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.duty_alert_pct, 90);
    assert_ne!(r.snapshot.pref_flags & settings::PREF_DUTY_ALERTS, 0);

    // Idle shutoff -> Off.
    let r = send_settings_req(&mut app, &mut p, 6, SettingsAction::SetIdleTimeout(false));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.pref_flags & settings::PREF_IDLE_TIMEOUT, 0);

    // Lights toggle -> Off clears both headlights and status LEDs.
    let r = send_settings_req(&mut app, &mut p, 7, SettingsAction::SetLights(false));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.pref_flags & settings::PREF_HEADLIGHTS, 0);
    assert_eq!(r.snapshot.pref_flags & settings::PREF_STATUS_LEDS, 0);

    // Sound toggle -> Off.
    let r = send_settings_req(&mut app, &mut p, 8, SettingsAction::SetSound(false));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.pref_flags & settings::PREF_BEEP, 0);

    // Verify unrelated prefs were completely preserved and mirrored in EEPROM.
    assert_eq!(app.store.prefs.status_brightness.get(), 35);
    assert_eq!(app.store.prefs.personal_color_hue, 142);
    assert_eq!(app.store.prefs.animation(AnimSlot::Boot), Effect::Wave);
    assert_eq!(app.store.prefs.animation(AnimSlot::Doze), Effect::Comet);
    assert_eq!(
        app.store.prefs.animation(AnimSlot::Shutdown),
        Effect::Sparkle
    );
    assert!(app.store.prefs.active_low_charge_sense());
    let stored = p.storage.expect("mirrored EEPROM written");
    for offset in [0, 64] {
        let rec = stored[offset..offset + PREFS_BYTES].try_into().unwrap();
        assert_eq!(Preferences::decode(rec), Some(app.store.prefs));
    }
}

#[test]
fn remote_settings_enforces_safety_gates_invalid_values_and_save_failure() {
    use lcm_protocol::settings::{self, SettingsAction, SettingsStatus};

    // 1. Stale telemetry rejects writes before first sample.
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let r = send_settings_req(&mut app, &mut p, 1, SettingsAction::SetSound(false));
    assert_eq!(r.status, SettingsStatus::StaleTelemetry);
    assert_eq!(r.snapshot.guard_flags & settings::GUARD_CAN_WRITE, 0);
    assert!(app.store.prefs.enable_beep());

    // 2. Riding rejects writes.
    p.reply = Some(riding_frame(20));
    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    let r = send_settings_req(&mut app, &mut p, 2, SettingsAction::SetBrightness(3));
    assert_eq!(r.status, SettingsStatus::NotStationary);
    assert_eq!(
        app.store.prefs.headlight_preset,
        lcm_core::prefs::HeadlightPreset::Full
    );

    // 3. Locked (Disabled) Refloat rejects writes.
    let feed_telemetry = |app: &mut App, p: &mut Mock, raw: [u8; 24]| {
        let len = usize::from(raw[1]) + 5;
        let kind = loop {
            let (_, k) = app.next_poll_request();
            if k == PollKind::Telemetry {
                break k;
            }
        };
        assert_eq!(
            app.observe_frame(kind, Some(&raw[..len]), p),
            AppAction::Continue
        );
    };
    feed_telemetry(
        &mut app,
        &mut p,
        refloat_frame(
            lcm_core::RefloatState::Disabled,
            FootpadState::None,
            0,
            600,
            None,
            &[],
        ),
    );
    let r = send_settings_req(&mut app, &mut p, 3, SettingsAction::SetSound(false));
    assert_eq!(r.status, SettingsStatus::Locked);

    // 4. Active footpad rejects writes.
    feed_telemetry(
        &mut app,
        &mut p,
        refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::Left,
            0,
            600,
            None,
            &[],
        ),
    );
    let r = send_settings_req(&mut app, &mut p, 4, SettingsAction::SetSound(false));
    assert_eq!(r.status, SettingsStatus::PadsActive);

    // 5. Open local menu rejects writes.
    feed_telemetry(&mut app, &mut p, parked_frame());
    app.menu.open(SettingSlot::Brightness, FootpadState::None);
    let r = send_settings_req(&mut app, &mut p, 5, SettingsAction::SetSound(false));
    assert_eq!(r.status, SettingsStatus::MenuActive);
    app.menu.close();

    // 6. Malformed operand (duty 75%) gets explicit InvalidValue reply.
    let mut bad = [0u8; settings::REQUEST_FRAME_LEN];
    bad[2..7].copy_from_slice(&settings::FRAME_PREFIX);
    bad[7] = settings::PROTOCOL_VERSION << 4;
    bad[8] = 6;
    bad[9] = settings::SettingsOp::SetDutyAlarm.id();
    bad[10] = 75;
    assert!(seal_short_frame(&mut bad));
    let (_, kind) = app.next_poll_request();
    assert_eq!(
        app.observe_frame(kind, Some(&bad), &mut p),
        AppAction::Continue
    );
    let mut resp_frame = [0u8; settings::RESPONSE_FRAME_LEN];
    let len = app
        .take_settings_reply_into(&mut resp_frame)
        .expect("invalid value ack");
    let resp =
        settings::decode_response_payload(parse_short_frame(&resp_frame[..len]).unwrap()).unwrap();
    assert_eq!(resp.seq, 6);
    assert_eq!(resp.status, SettingsStatus::InvalidValue);

    // 7. EEPROM failure returns SaveFailed with PREFS_SAVED cleared (never claims saved).
    p.fail_eeprom_writes = true;
    let r = send_settings_req(&mut app, &mut p, 7, SettingsAction::SetBrightness(3));
    assert_eq!(r.status, SettingsStatus::SaveFailed);
    assert_eq!(r.snapshot.guard_flags & settings::GUARD_PREFS_SAVED, 0);
}

#[test]
fn generic_vesc_settings_reply_refreshes_telemetry_on_cmd51_response() {
    use lcm_protocol::settings::{self, SettingsAction, SettingsStatus};

    let mut p = Mock {
        reply: None,
        battery_permille: Some(720),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    // Trigger VESC fallback.
    for _ in 0..8 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    let vesc_still = vesc_selective_frame(600, 720);
    let (_, kind) = app.next_poll_request();
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_still), &mut p),
        AppAction::Continue
    );

    // Receive GET settings request, send SettingsReply, receive cmd 51 reply.
    let r = send_settings_req(&mut app, &mut p, 9, SettingsAction::Get);
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_ne!(r.snapshot.guard_flags & settings::GUARD_CAN_WRITE, 0);
    assert_eq!(
        app.observe_frame(PollKind::SettingsReply, Some(&vesc_still), &mut p),
        AppAction::Continue
    );
    assert!(app.telemetry.allows_enter_ota());
    assert!(app.telemetry.is_fresh());
}

fn arb_settings_action() -> impl Strategy<Value = lcm_protocol::settings::SettingsAction> {
    use lcm_protocol::settings::SettingsAction;
    prop_oneof![
        Just(SettingsAction::Get),
        (0u8..lcm_protocol::settings::HEADLIGHT_PRESET_COUNT)
            .prop_map(SettingsAction::SetBrightness),
        (0u8..lcm_protocol::settings::EFFECT_COUNT).prop_map(SettingsAction::SetBarEffect),
        prop::sample::select(&lcm_protocol::settings::DUTY_ALARM_STOPS[..])
            .prop_map(SettingsAction::SetDutyAlarm),
        any::<bool>().prop_map(SettingsAction::SetIdleTimeout),
        any::<bool>().prop_map(SettingsAction::SetLights),
        any::<bool>().prop_map(SettingsAction::SetSound),
    ]
}

fn arb_invalid_settings_op_val() -> impl Strategy<Value = (u8, u8)> {
    use lcm_protocol::settings::{
        EFFECT_COUNT, HEADLIGHT_PRESET_COUNT, SettingsOp, is_duty_alarm_stop,
    };
    prop_oneof![
        (1u8..=u8::MAX).prop_map(|v| (SettingsOp::Get.id(), v)),
        (HEADLIGHT_PRESET_COUNT..=u8::MAX).prop_map(|v| (SettingsOp::SetBrightness.id(), v)),
        (EFFECT_COUNT..=u8::MAX).prop_map(|v| (SettingsOp::SetBarEffect.id(), v)),
        (0u8..=u8::MAX)
            .prop_filter("must not be valid stop", |&v| !is_duty_alarm_stop(v))
            .prop_map(|v| (SettingsOp::SetDutyAlarm.id(), v)),
        (2u8..=u8::MAX).prop_map(|v| (SettingsOp::SetIdleTimeout.id(), v)),
        (2u8..=u8::MAX).prop_map(|v| (SettingsOp::SetLights.id(), v)),
        (2u8..=u8::MAX).prop_map(|v| (SettingsOp::SetSound.id(), v)),
        (7u8..=u8::MAX, any::<u8>()),
    ]
}

fn feed_telemetry_frame(app: &mut App, p: &mut Mock, raw: [u8; 24]) {
    let len = usize::from(raw[1]) + 5;
    let kind = loop {
        let (_, k) = app.next_poll_request();
        if k == PollKind::Telemetry {
            break k;
        }
    };
    assert_eq!(
        app.observe_frame(kind, Some(&raw[..len]), p),
        AppAction::Continue
    );
}

#[derive(Clone, Copy, Debug)]
enum GateScenario {
    Stale,
    Locked,
    Fault,
    Riding,
    Pads(FootpadState),
    Parked,
}

fn arb_gate_scenario() -> impl Strategy<Value = GateScenario> {
    prop_oneof![
        Just(GateScenario::Stale),
        Just(GateScenario::Locked),
        Just(GateScenario::Fault),
        Just(GateScenario::Riding),
        prop::sample::select(&[FootpadState::Left, FootpadState::Right, FootpadState::Both][..])
            .prop_map(GateScenario::Pads),
        Just(GateScenario::Parked),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn remote_settings_sequence_preserves_unrelated_prefs_and_mirrors_eeprom(
        initial in arb_prefs(),
        ops in prop::collection::vec((any::<u8>(), arb_settings_action(), any::<bool>()), 1..=20),
    ) {
        use lcm_protocol::settings::{self, SettingsAction, SettingsStatus};

        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
        app.store.prefs = initial;
        app.store.mark_dirty();
        prop_assert!(app.store.flush_now(&mut p));
        p.writes.clear();

        // Prime fresh parked telemetry.
        let mut rx = [0; lcm_core::MAX_FRAME];
        prop_assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);

        let mut model = initial;
        let mut model_dirty = false;
        let mut model_attempts = 0u8;

        for (seq, action, fail_eeprom) in ops {
            p.writes.clear();
            p.fail_eeprom_writes = fail_eeprom;
            let resp = send_settings_req(&mut app, &mut p, seq, action);
            prop_assert_eq!(resp.seq, seq);

            if action == SettingsAction::Get {
                prop_assert_eq!(resp.status, SettingsStatus::Ok);
                prop_assert!(p.writes.is_empty());
                prop_assert_eq!(app.store.prefs, model);
            } else {
                let prev = model;
                match action {
                    SettingsAction::Get => unreachable!(),
                    SettingsAction::SetBrightness(raw) => {
                        let preset = lcm_core::prefs::HeadlightPreset::from_wire_id(raw).unwrap();
                        model.apply_headlight_preset(preset);
                    }
                    SettingsAction::SetBarEffect(raw) => {
                        let effect = Effect::from_wire_id(raw).unwrap();
                        model.apply_bar_effect(effect);
                    }
                    SettingsAction::SetDutyAlarm(pct) => {
                        let thr = lcm_core::prefs::DutyAlertThreshold::try_new(pct).unwrap();
                        model.apply_duty_alarm(thr);
                    }
                    SettingsAction::SetIdleTimeout(on) => {
                        model.apply_idle_timeout(on);
                    }
                    SettingsAction::SetLights(on) => {
                        model.apply_lights_enabled(on);
                    }
                    SettingsAction::SetSound(on) => {
                        model.apply_sound_enabled(on);
                    }
                }
                if model != prev || model_dirty {
                    model_dirty = true;
                    model_attempts = MAX_WRITE_ATTEMPTS;
                }
                let expected_ok = if !model_dirty {
                    true
                } else if fail_eeprom {
                    model_attempts = model_attempts.saturating_sub(1);
                    false
                } else {
                    model_dirty = false;
                    model_attempts = 0;
                    true
                };
                prop_assert_eq!(
                    resp.status,
                    if expected_ok { SettingsStatus::Ok } else { SettingsStatus::SaveFailed }
                );
                if expected_ok {
                    prop_assert_ne!(resp.snapshot.guard_flags & settings::GUARD_PREFS_SAVED, 0);
                    let stored = p.storage.expect("mirrored EEPROM written");
                    for offset in [0, 64] {
                        let rec = stored[offset..offset + PREFS_BYTES].try_into().unwrap();
                        prop_assert_eq!(Preferences::decode(rec), Some(model));
                    }
                } else {
                    prop_assert_eq!(resp.snapshot.guard_flags & settings::GUARD_PREFS_SAVED, 0);
                }
                if let SettingsAction::SetBrightness(_) = action {
                    prop_assert_eq!(
                        app.lighting.effective_headlight(Percent::MAX, true),
                        model.headlight_brightness
                    );
                }
            }

            // Snapshot always mirrors live model and domain constraints.
            prop_assert!(resp.snapshot.is_valid());
            prop_assert_eq!(resp.snapshot.pref_flags, model.flags & settings::PREF_FLAGS_MASK);
            prop_assert_eq!(resp.snapshot.headlight_preset, model.headlight_preset.id());
            prop_assert_eq!(resp.snapshot.headlight_brightness, model.headlight_brightness.get());
            prop_assert_eq!(resp.snapshot.idle_effect, model.animation(AnimSlot::Idle).id());
            prop_assert_eq!(resp.snapshot.ride_effect, model.animation(AnimSlot::Ride).id());
            prop_assert_eq!(resp.snapshot.duty_alert_pct, model.duty_alert_pct.get());

            // Unrelated prefs are never modified by remote settings.
            prop_assert_eq!(app.store.prefs.status_brightness, initial.status_brightness);
            prop_assert_eq!(app.store.prefs.personal_color_hue, initial.personal_color_hue);
            prop_assert_eq!(app.store.prefs.animation(AnimSlot::Boot), initial.animation(AnimSlot::Boot));
            prop_assert_eq!(app.store.prefs.animation(AnimSlot::Doze), initial.animation(AnimSlot::Doze));
            prop_assert_eq!(app.store.prefs.animation(AnimSlot::Shutdown), initial.animation(AnimSlot::Shutdown));
            prop_assert_eq!(
                app.store.prefs.active_low_charge_sense(),
                initial.active_low_charge_sense()
            );
        }
    }

    #[test]
    fn remote_settings_write_gate_precedence_and_invalid_values(
        scenario in arb_gate_scenario(),
        menu_active in any::<bool>(),
        dirty in any::<bool>(),
        seq in any::<u8>(),
        action in arb_settings_action(),
        bad_pair in arb_invalid_settings_op_val(),
        send_malformed in any::<bool>(),
    ) {
        use lcm_protocol::settings::{self, SettingsAction, SettingsStatus};

        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        let initial_prefs = app.store.prefs;
        if dirty {
            app.store.mark_dirty();
        }
        match scenario {
            GateScenario::Stale => {}
            GateScenario::Locked => {
                feed_telemetry_frame(
                    &mut app,
                    &mut p,
                    refloat_frame(
                        lcm_core::RefloatState::Disabled,
                        FootpadState::None,
                        0,
                        600,
                        None,
                        &[],
                    ),
                );
            }
            GateScenario::Fault => {
                let mut payload = [0u8; 12];
                payload[0] = 36;
                payload[1] = 101;
                payload[2] = 24;
                payload[3] = lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f;
                payload[4] = 3;
                let v = 600i16.to_be_bytes();
                payload[10] = v[0];
                payload[11] = v[1];
                feed_telemetry_frame(&mut app, &mut p, frame(&payload));
            }
            GateScenario::Riding => {
                feed_telemetry_frame(&mut app, &mut p, riding_frame(25));
            }
            GateScenario::Pads(pads) => {
                feed_telemetry_frame(
                    &mut app,
                    &mut p,
                    refloat_frame(
                        lcm_core::RefloatState::FaultStartup,
                        pads,
                        0,
                        600,
                        None,
                        &[],
                    ),
                );
            }
            GateScenario::Parked => {
                feed_telemetry_frame(&mut app, &mut p, parked_frame());
            }
        }
        if menu_active {
            app.menu.open(SettingSlot::Brightness, FootpadState::None);
        }

        let expected_denial = match scenario {
            GateScenario::Stale => Some(SettingsStatus::StaleTelemetry),
            GateScenario::Locked => Some(SettingsStatus::Locked),
            GateScenario::Fault => Some(SettingsStatus::FaultActive),
            GateScenario::Riding => Some(SettingsStatus::NotStationary),
            GateScenario::Pads(_) => Some(SettingsStatus::PadsActive),
            GateScenario::Parked if menu_active => Some(SettingsStatus::MenuActive),
            GateScenario::Parked => None,
        };

        p.writes.clear();
        let resp = if send_malformed {
            let mut bad = [0u8; settings::REQUEST_FRAME_LEN];
            bad[2..7].copy_from_slice(&settings::FRAME_PREFIX);
            bad[7] = settings::PROTOCOL_VERSION << 4;
            bad[8] = seq;
            bad[9] = bad_pair.0;
            bad[10] = bad_pair.1;
            prop_assert!(seal_short_frame(&mut bad));
            let (_, kind) = app.next_poll_request();
            prop_assert_eq!(app.observe_frame(kind, Some(&bad), &mut p), AppAction::Continue);
            let mut resp_frame = [0u8; settings::RESPONSE_FRAME_LEN];
            let len = app.take_settings_reply_into(&mut resp_frame).expect("invalid ack");
            settings::decode_response_payload(parse_short_frame(&resp_frame[..len]).unwrap()).unwrap()
        } else {
            send_settings_req(&mut app, &mut p, seq, action)
        };

        prop_assert_eq!(resp.seq, seq);
        let flags = resp.snapshot.guard_flags;
        prop_assert_eq!(flags & settings::GUARD_PREFS_SAVED != 0, !app.store.is_dirty());
        prop_assert_eq!(flags & settings::GUARD_CAN_WRITE != 0, expected_denial.is_none());
        prop_assert_eq!(flags & settings::GUARD_MENU_ACTIVE != 0, menu_active);

        if send_malformed {
            prop_assert_eq!(resp.status, SettingsStatus::InvalidValue);
            prop_assert_eq!(app.store.prefs, initial_prefs);
            prop_assert!(p.writes.is_empty());
        } else if action == SettingsAction::Get {
            prop_assert_eq!(resp.status, SettingsStatus::Ok);
            prop_assert_eq!(app.store.prefs, initial_prefs);
            prop_assert!(p.writes.is_empty());
        } else if let Some(denial) = expected_denial {
            prop_assert_eq!(resp.status, denial);
            prop_assert_eq!(app.store.prefs, initial_prefs);
            prop_assert!(p.writes.is_empty());
        } else {
            prop_assert_eq!(resp.status, SettingsStatus::Ok);
            prop_assert!(!app.store.is_dirty());
        }
    }
}
