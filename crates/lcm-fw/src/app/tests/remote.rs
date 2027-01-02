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
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&req_frame), p),
        AppAction::Continue
    );
    let mut resp_frame = [0u8; settings::RESPONSE_FRAME_LEN];
    assert!(app.take_settings_reply_into(&mut resp_frame));
    let payload = parse_short_frame(&resp_frame).expect("valid reply frame");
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
    app.store
        .prefs
        .apply_animation(AnimSlot::Boot, Effect::Wave);
    app.store
        .prefs
        .apply_animation(AnimSlot::Doze, Effect::Comet);
    app.store
        .prefs
        .apply_animation(AnimSlot::Shutdown, Effect::Sparkle);
    app.store.prefs.latch_active_low_charge_sense();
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
    assert_ne!(get.snapshot.guard_flags() & settings::GUARD_CAN_WRITE, 0);
    assert_ne!(get.snapshot.guard_flags() & settings::GUARD_PREFS_SAVED, 0);
    assert_eq!(get.snapshot.pref_flags(), 0x1f);
    assert_eq!(app.store.prefs.encode()[3], 0x3f);
    assert_eq!(get.snapshot.headlight_preset(), 0);
    assert_eq!(get.snapshot.headlight_brightness(), 100);
    assert_eq!(get.snapshot.idle_effect(), Effect::Battery.id());
    assert_eq!(get.snapshot.ride_effect(), Effect::Rainbow.id());
    assert_eq!(get.snapshot.duty_alert_pct(), 70);
    assert_eq!(get.snapshot.personal_color_hue(), 142);
    assert!(p.writes.is_empty());

    // Brightness -> Medium (preset 2 = 40%).
    let r = send_settings_req(&mut app, &mut p, 2, SettingsAction::SetBrightness(2));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.headlight_preset(), 2);
    assert_eq!(r.snapshot.headlight_brightness(), 40);
    assert_eq!(
        app.lighting.effective_headlight(Percent::MAX, true),
        Percent::try_new(40).unwrap()
    );
    assert_eq!(p.writes.len(), 2);

    // Off clears status LEDs, then Battery restores status LEDs and uses Rainbow for riding.
    let r = send_settings_req(
        &mut app,
        &mut p,
        3,
        SettingsAction::SetBarEffect(Effect::Off.id()),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.idle_effect(), Effect::Off.id());
    assert_eq!(r.snapshot.ride_effect(), Effect::Off.id());
    assert_eq!(r.snapshot.pref_flags() & settings::PREF_STATUS_LEDS, 0);
    let r = send_settings_req(
        &mut app,
        &mut p,
        4,
        SettingsAction::SetBarEffect(Effect::Battery.id()),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.idle_effect(), Effect::Battery.id());
    assert_eq!(r.snapshot.ride_effect(), Effect::Rainbow.id());
    assert_ne!(r.snapshot.pref_flags() & settings::PREF_STATUS_LEDS, 0);

    // Duty alarm -> 90% keeps duty alerts enabled.
    let r = send_settings_req(&mut app, &mut p, 5, SettingsAction::SetDutyAlarm(90));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.duty_alert_pct(), 90);
    assert_ne!(r.snapshot.pref_flags() & settings::PREF_DUTY_ALERTS, 0);

    // Idle shutoff -> Off.
    let r = send_settings_req(&mut app, &mut p, 6, SettingsAction::SetIdleTimeout(false));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.pref_flags() & settings::PREF_IDLE_TIMEOUT, 0);

    // Lights toggle -> Off clears both headlights and status LEDs.
    let r = send_settings_req(&mut app, &mut p, 7, SettingsAction::SetLights(false));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.pref_flags() & settings::PREF_HEADLIGHTS, 0);
    assert_eq!(r.snapshot.pref_flags() & settings::PREF_STATUS_LEDS, 0);

    // Sound toggle -> Off.
    let r = send_settings_req(&mut app, &mut p, 8, SettingsAction::SetSound(false));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.pref_flags() & settings::PREF_BEEP, 0);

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
    assert_eq!(r.snapshot.guard_flags() & settings::GUARD_CAN_WRITE, 0);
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
        let len = usize::from(raw[1]) + SHORT_FRAME_OVERHEAD;
        let kind = loop {
            let k = app.next_poll_request().kind();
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
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&bad), &mut p),
        AppAction::Continue
    );
    let mut resp_frame = [0u8; settings::RESPONSE_FRAME_LEN];
    assert!(app.take_settings_reply_into(&mut resp_frame));
    let resp = settings::decode_response_payload(parse_short_frame(&resp_frame).unwrap()).unwrap();
    assert_eq!(resp.seq, 6);
    assert_eq!(resp.status, SettingsStatus::InvalidValue);

    // 7. EEPROM failure returns SaveFailed with PREFS_SAVED cleared (never claims saved).
    p.fail_eeprom_writes = true;
    let r = send_settings_req(&mut app, &mut p, 7, SettingsAction::SetBrightness(3));
    assert_eq!(r.status, SettingsStatus::SaveFailed);
    assert_eq!(r.snapshot.guard_flags() & settings::GUARD_PREFS_SAVED, 0);
    assert!(app.store.is_dirty());

    // The same value still flushes a pending edit once EEPROM recovers.
    p.fail_eeprom_writes = false;
    p.writes.clear();
    let r = send_settings_req(&mut app, &mut p, 8, SettingsAction::SetBrightness(3));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_ne!(r.snapshot.guard_flags() & settings::GUARD_PREFS_SAVED, 0);
    assert_eq!(p.writes.len(), 2);
    assert!(!app.store.is_dirty());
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
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_still), &mut p),
        AppAction::Continue
    );

    // Receive GET settings request, send SettingsReply, receive cmd 51 reply.
    let r = send_settings_req(&mut app, &mut p, 9, SettingsAction::Get);
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_ne!(r.snapshot.guard_flags() & settings::GUARD_CAN_WRITE, 0);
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
        prop_oneof![
            Just(SettingsAction::Get),
            (0u8..lcm_protocol::settings::HEADLIGHT_PRESET_COUNT)
                .prop_map(SettingsAction::SetBrightness),
            (0u8..lcm_protocol::settings::EFFECT_COUNT).prop_map(SettingsAction::SetBarEffect),
            (0u8..lcm_protocol::settings::EFFECT_COUNT)
                .prop_map(|id| SettingsAction::PreviewBarEffect(Some(id))),
            Just(SettingsAction::PreviewBarEffect(None)),
        ],
        prop_oneof![
            prop::sample::select(&lcm_protocol::settings::DUTY_ALARM_STOPS[..])
                .prop_map(SettingsAction::SetDutyAlarm),
            any::<bool>().prop_map(SettingsAction::SetIdleTimeout),
            any::<bool>().prop_map(SettingsAction::SetLights),
            any::<bool>().prop_map(SettingsAction::SetSound),
            any::<u8>().prop_map(SettingsAction::SetPersonalColor),
            any::<u8>().prop_map(SettingsAction::PreviewPersonalColor),
        ],
    ]
}

fn arb_invalid_settings_op_val() -> impl Strategy<Value = (u8, u8)> {
    use lcm_protocol::settings::{
        EFFECT_COUNT, HEADLIGHT_PRESET_COUNT, SettingsOp, is_duty_alarm_stop,
    };
    prop_oneof![
        (1u8..=u8::MAX).prop_map(|v| (SettingsOp::Get.id(), v)),
        (HEADLIGHT_PRESET_COUNT..=u8::MAX).prop_map(|v| (SettingsOp::SetBrightness.id(), v)),
        prop_oneof![EFFECT_COUNT..=0x7fu8, 0x99u8..=0xfeu8]
            .prop_map(|v| (SettingsOp::SetBarEffect.id(), v)),
        (0u8..=u8::MAX)
            .prop_filter("must not be valid stop", |&v| !is_duty_alarm_stop(v))
            .prop_map(|v| (SettingsOp::SetDutyAlarm.id(), v)),
        (2u8..=u8::MAX).prop_map(|v| (SettingsOp::SetIdleTimeout.id(), v)),
        (2u8..=u8::MAX).prop_map(|v| (SettingsOp::SetLights.id(), v)),
        (2u8..=u8::MAX).prop_map(|v| (SettingsOp::SetSound.id(), v)),
        (9u8..=u8::MAX, any::<u8>()),
    ]
}

fn feed_telemetry_frame(app: &mut App, p: &mut Mock, raw: [u8; 24]) {
    let len = usize::from(raw[1]) + SHORT_FRAME_OVERHEAD;
    let kind = loop {
        let k = app.next_poll_request().kind();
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

            if action == SettingsAction::Get
                || matches!(
                    action,
                    SettingsAction::PreviewBarEffect(_) | SettingsAction::PreviewPersonalColor(_)
                )
            {
                prop_assert_eq!(resp.status, SettingsStatus::Ok);
                prop_assert!(p.writes.is_empty());
                prop_assert_eq!(app.store.prefs, model);
            } else {
                let prev = model;
                match action {
                    SettingsAction::Get
                    | SettingsAction::PreviewBarEffect(_)
                    | SettingsAction::PreviewPersonalColor(_) => {
                        return Err(TestCaseError::fail(std::format!(
                            "unexpected non-write action: {action:?}"
                        )));
                    }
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
                    SettingsAction::SetPersonalColor(hue) => {
                        model.personal_color_hue = hue;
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
                    prop_assert_ne!(resp.snapshot.guard_flags() & settings::GUARD_PREFS_SAVED, 0);
                    let stored = p.storage.expect("mirrored EEPROM written");
                    for offset in [0, 64] {
                        let rec = stored[offset..offset + PREFS_BYTES].try_into().unwrap();
                        prop_assert_eq!(Preferences::decode(rec), Some(model));
                    }
                } else {
                    prop_assert_eq!(resp.snapshot.guard_flags() & settings::GUARD_PREFS_SAVED, 0);
                }
                if let SettingsAction::SetBrightness(_) = action {
                    prop_assert_eq!(
                        app.lighting.effective_headlight(Percent::MAX, true),
                        model.headlight_brightness
                    );
                }
            }

            // Snapshot always mirrors live model and domain constraints.
            prop_assert_eq!(resp.snapshot.pref_flags(), model.encode()[3] & 0x1f);
            prop_assert_eq!(resp.snapshot.headlight_preset(), model.headlight_preset.id());
            prop_assert_eq!(resp.snapshot.headlight_brightness(), model.headlight_brightness.get());
            prop_assert_eq!(resp.snapshot.idle_effect(), model.animation(AnimSlot::Idle).id());
            prop_assert_eq!(resp.snapshot.ride_effect(), model.animation(AnimSlot::Ride).id());
            prop_assert_eq!(resp.snapshot.duty_alert_pct(), model.duty_alert_pct.get());
            prop_assert_eq!(resp.snapshot.personal_color_hue(), model.personal_color_hue);

            // Unrelated prefs are never modified by remote settings.
            prop_assert_eq!(app.store.prefs.status_brightness, initial.status_brightness);
            prop_assert_eq!(app.store.prefs.personal_color_hue, model.personal_color_hue);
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
                payload[..3].copy_from_slice(&refloat_protocol::LCM_POLL_HEADER);
                payload[3] = LcmFlags {
                    state: lcm_core::RefloatState::FaultStartup,
                    footpad: FootpadState::None,
                    handtest: false,
                }
                .encode();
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
            let kind = app.next_poll_request().kind();
            prop_assert_eq!(app.observe_frame(kind, Some(&bad), &mut p), AppAction::Continue);
            let mut resp_frame = [0u8; settings::RESPONSE_FRAME_LEN];
            assert!(app.take_settings_reply_into(&mut resp_frame));
            settings::decode_response_payload(parse_short_frame(&resp_frame).unwrap()).unwrap()
        } else {
            send_settings_req(&mut app, &mut p, seq, action)
        };

        prop_assert_eq!(resp.seq, seq);
        let flags = resp.snapshot.guard_flags();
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
        } else if matches!(
            action,
            SettingsAction::PreviewBarEffect(_) | SettingsAction::PreviewPersonalColor(_)
        ) {
            prop_assert_eq!(resp.status, SettingsStatus::Ok);
            prop_assert_eq!(app.store.prefs, initial_prefs);
            prop_assert!(p.writes.is_empty());
        } else {
            prop_assert_eq!(resp.status, SettingsStatus::Ok);
            prop_assert!(!app.store.is_dirty());
        }
    }
}

#[test]
fn unchanged_bar_effect_write_clears_preview_without_persisting() {
    use lcm_protocol::settings::{SettingsAction, SettingsStatus};

    let mut p = Mock {
        reply: Some(parked_frame()),
        battery_permille: Some(720),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store
        .prefs
        .apply_animation(AnimSlot::Idle, Effect::Battery);
    app.store
        .prefs
        .apply_animation(AnimSlot::Boot, Effect::Battery);
    app.lighting.observe_battery(Percent::try_new(72).unwrap());

    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    let saved_prefs = app.store.prefs;
    p.writes.clear();

    let render_once = |app: &mut App, p: &mut Mock, flags: LightingFlags| {
        let input = LightingInput {
            telemetry: app.telemetry.display(),
            prefs: &app.store.prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::charge::ChargeState::None,
            flags,
            phase: 0,
            dt_ms: 25,
        };
        app.lighting.render(p, input);
        p.pixels
    };

    // Baseline parked battery bar has pixels 0..8 lit and 8..10 dark.
    let parked = LightingFlags::default().with_parked_display(true);
    let base_pixels = render_once(&mut app, &mut p, parked);
    assert!(base_pixels[..8].iter().all(|px| *px != [0; 3]));
    assert_eq!(base_pixels[8..], [[0; 3]; 2]);

    // Preview Wave in RAM without touching prefs or EEPROM.
    let r = send_settings_req(
        &mut app,
        &mut p,
        1,
        SettingsAction::PreviewBarEffect(Some(Effect::Wave.id())),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(app.store.prefs, saved_prefs);
    assert!(p.writes.is_empty());

    // Simulate stationary cmd 51 SettingsReply with parked display briefly disabled.
    let vesc_still = vesc_selective_frame(600, 720);
    assert_eq!(
        app.observe_frame(PollKind::SettingsReply, Some(&vesc_still), &mut p),
        AppAction::Continue
    );
    let mut expected_anim = Animator::new();
    let mut expected_wave = [[0u8; 3]; BAR_PIXELS];
    expected_anim.render_effect(
        Effect::Wave,
        0,
        lcm_core::anim::scale_pct_to_u8(app.store.prefs.status_brightness),
        &mut expected_wave,
    );
    let wave_pixels = render_once(&mut app, &mut p, LightingFlags::default());
    assert_eq!(wave_pixels, expected_wave);

    // Preview Off decays the bar to all zeros without modifying prefs or EEPROM.
    let r = send_settings_req(
        &mut app,
        &mut p,
        2,
        SettingsAction::PreviewBarEffect(Some(Effect::Off.id())),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(app.store.prefs, saved_prefs);
    assert!(p.writes.is_empty());
    let mut off_pixels = wave_pixels;
    for _ in 0..60 {
        off_pixels = render_once(&mut app, &mut p, parked);
    }
    assert_eq!(off_pixels, [[0; 3]; BAR_PIXELS]);

    // Re-selecting the saved effect clears its preview even with no EEPROM edit.
    let r = send_settings_req(
        &mut app,
        &mut p,
        3,
        SettingsAction::SetBarEffect(Effect::Battery.id()),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(app.store.prefs, saved_prefs);
    assert!(p.writes.is_empty());
    let reverted = render_once(&mut app, &mut p, parked);
    assert_eq!(reverted, base_pixels);
}

#[test]
fn personal_color_set_persists_and_preview_renders_without_eeprom_writes() {
    use lcm_protocol::settings::{SettingsAction, SettingsStatus};

    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store
        .prefs
        .apply_animation(AnimSlot::Idle, Effect::Solid);
    app.store
        .prefs
        .apply_animation(AnimSlot::Boot, Effect::Solid);
    app.store.prefs.personal_color_hue = 0;

    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    p.writes.clear();

    let render_once = |app: &mut App, p: &mut Mock, telemetry_override: Option<Telemetry>| {
        let fallback = telemetry_override
            .as_ref()
            .map(Telemetry::display_sample)
            .or_else(|| app.telemetry.display().copied());
        let input = LightingInput {
            telemetry: fallback.as_ref(),
            prefs: &app.store.prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: super::charge::ChargeState::None,
            flags: LightingFlags::default().with_parked_display(true),
            phase: 0,
            dt_ms: 25,
        };
        app.lighting.render(p, input);
        p.pixels
    };

    // Preview green hue (85) without mutating prefs or writing EEPROM.
    let r = send_settings_req(
        &mut app,
        &mut p,
        1,
        SettingsAction::PreviewPersonalColor(85),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.personal_color_hue(), 0);
    assert_eq!(app.store.prefs.personal_color_hue, 0);
    assert!(p.writes.is_empty());
    let green_pixels = render_once(&mut app, &mut p, None);
    assert!(green_pixels[0][1] > green_pixels[0][0]);

    // Preview hue also overrides footpad indicator RGB (`pad_rgb`).
    let mut pad_sample = safe_telemetry();
    pad_sample.pads = FootpadState::Left;
    let pad_pixels = render_once(&mut app, &mut p, Some(pad_sample));
    assert!(pad_pixels[0][1] > pad_pixels[0][0]);
    assert_eq!(pad_pixels[5..], [[0; 3]; 5]);

    // Clear preview reverts back to saved red (hue 0).
    let r = send_settings_req(&mut app, &mut p, 2, SettingsAction::PreviewBarEffect(None));
    assert_eq!(r.status, SettingsStatus::Ok);
    let red_pixels = render_once(&mut app, &mut p, None);
    assert!(red_pixels[0][0] > red_pixels[0][1]);

    // SetPersonalColor persists hue to mirrored EEPROM and updates snapshot.
    let r = send_settings_req(&mut app, &mut p, 3, SettingsAction::SetPersonalColor(170));
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(r.snapshot.personal_color_hue(), 170);
    assert_eq!(app.store.prefs.personal_color_hue, 170);
    assert_eq!(p.writes.len(), 2);
    let stored = p.storage.expect("mirrored EEPROM written");
    for offset in [0, 64] {
        let rec = stored[offset..offset + PREFS_BYTES].try_into().unwrap();
        assert_eq!(Preferences::decode(rec), Some(app.store.prefs));
    }

    // PreviewPersonalColor falls back to Solid when the active effect ignores personal_color_hue
    // (such as Weld) and overrides ChargeState::Full so bench color/effect previews stay visible.
    app.store
        .prefs
        .apply_animation(AnimSlot::Idle, Effect::Weld);
    let r = send_settings_req(
        &mut app,
        &mut p,
        4,
        SettingsAction::PreviewPersonalColor(85),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    let fallback = app.telemetry.display().copied();
    let charge_input = LightingInput {
        telemetry: fallback.as_ref(),
        prefs: &app.store.prefs,
        mode: IdleMode::Active,
        active_slot: None,
        charge_state: super::charge::ChargeState::Full,
        flags: LightingFlags::default().with_parked_display(true),
        phase: 0,
        dt_ms: 25,
    };
    app.lighting.render(&mut p, charge_input);
    // Solid green across all 10 pixels (pure green hue 85: R=0, G>0, B=0).
    assert!(p.pixels.iter().all(|&[r, g, b]| r == 0 && g > 0 && b == 0));

    // Clearing the preview restores the Full charge bar.
    let r = send_settings_req(&mut app, &mut p, 5, SettingsAction::PreviewBarEffect(None));
    assert_eq!(r.status, SettingsStatus::Ok);
    let charge_input = LightingInput {
        telemetry: fallback.as_ref(),
        prefs: &app.store.prefs,
        mode: IdleMode::Active,
        active_slot: None,
        charge_state: super::charge::ChargeState::Full,
        flags: LightingFlags::default().with_parked_display(true),
        phase: 0,
        dt_ms: 25,
    };
    app.lighting.render(&mut p, charge_input);
    // ChargeState::Full renders pale green [50, 150, 50] scaled (non-zero R and B).
    assert!(p.pixels[0][0] > 0 && p.pixels[0][1] > p.pixels[0][0] && p.pixels[0][2] > 0);
}

#[test]
fn remote_settings_wakes_idle_dozing() {
    use lcm_protocol::settings::{SettingsAction, SettingsStatus};

    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);

    let enter_dozing = |app: &mut App| {
        for _ in 0..crate::power::IDLE_DOZING_AT {
            app.idle.update(false, ShutdownEvidence::Parked);
        }
        assert_eq!(app.idle.mode(), IdleMode::Dozing);
    };

    enter_dozing(&mut app);
    let r = send_settings_req(
        &mut app,
        &mut p,
        1,
        SettingsAction::PreviewBarEffect(Some(Effect::Breathe.id())),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(app.idle.mode(), IdleMode::Active);

    enter_dozing(&mut app);
    let r = send_settings_req(
        &mut app,
        &mut p,
        2,
        SettingsAction::SetBarEffect(Effect::Breathe.id()),
    );
    assert_eq!(r.status, SettingsStatus::Ok);
    assert_eq!(app.idle.mode(), IdleMode::Active);
}

#[test]
fn save_failed_reloads_debounce_instead_of_burning_retries() {
    use lcm_protocol::settings::{SettingsAction, SettingsStatus};

    let mut p = Mock {
        reply: Some(parked_frame()),
        fail_eeprom_writes: true,
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    p.writes.clear();

    let r = send_settings_req(&mut app, &mut p, 1, SettingsAction::SetBrightness(2));
    assert_eq!(r.status, SettingsStatus::SaveFailed);
    assert_eq!(p.writes.len(), 1);

    // 26 frames contain 98.8 headlight-divider updates, so attempt 2 stays pending.
    for _ in 0..26 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert_eq!(p.writes.len(), 1);

    // Frame 27 crosses the 100-update debounce boundary and triggers attempt 2.
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert_eq!(p.writes.len(), 2);

    // The retry boundary starts at a different 20 ms divider phase, so 25 frames
    // remain below the next 100-update interval.
    for _ in 0..25 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert_eq!(p.writes.len(), 2);

    // Frame 53 triggers final attempt 3 and stops retrying.
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert_eq!(p.writes.len(), usize::from(MAX_WRITE_ATTEMPTS));
    for _ in 0..30 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert_eq!(p.writes.len(), usize::from(MAX_WRITE_ATTEMPTS));
}

#[test]
fn consecutive_displaced_refloat_probes_do_not_enter_vesc_fallback() {
    use lcm_protocol::settings::{SettingsAction, SettingsStatus};

    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let vesc_still = vesc_selective_frame(600, 720);

    for seq in 0u8..10 {
        let r = send_settings_req(&mut app, &mut p, seq, SettingsAction::Get);
        assert_eq!(r.status, SettingsStatus::Ok);
        assert_eq!(
            app.observe_frame(PollKind::SettingsReply, Some(&vesc_still), &mut p),
            AppAction::Continue
        );
        assert!(!app.telemetry.in_vesc_fallback());
    }

    let request = app.next_poll_request();
    let (next_tx, kind) = (request.frame(), request.kind());
    assert_eq!(kind, PollKind::Telemetry);
    assert_ne!(next_tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
}

#[test]
fn consecutive_settings_requests_age_freshness_raise_comm_fault_and_allow_shutdown() {
    use lcm_protocol::settings::{self, SettingsAction, SettingsStatus};

    let encode_req = |seq: u8, action: SettingsAction| {
        let mut req_frame = [0u8; settings::REQUEST_FRAME_LEN];
        assert!(settings::encode_request_into(
            settings::SettingsRequest { seq, action },
            &mut req_frame
        ));
        req_frame
    };
    let take_reply = |app: &mut App| {
        let mut resp_frame = [0u8; settings::RESPONSE_FRAME_LEN];
        assert!(app.take_settings_reply_into(&mut resp_frame));
        settings::decode_response_payload(parse_short_frame(&resp_frame).unwrap()).unwrap()
    };

    // 1. Repeated valid settings requests displacing cmd 51 on PollKind::SettingsReply.
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(app.telemetry.is_fresh());

    // First settings request on PollKind::Telemetry preserves freshness for normal bridge cadence.
    let get1 = encode_req(1, SettingsAction::Get);
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&get1), &mut p),
        AppAction::Continue
    );
    let r1 = take_reply(&mut app);
    assert_eq!(r1.status, SettingsStatus::Ok);
    assert_ne!(r1.snapshot.guard_flags() & settings::GUARD_CAN_WRITE, 0);
    assert!(app.telemetry.is_fresh());

    // Consecutive request on PollKind::SettingsReply (no cmd 51) ages freshness and blocks writes.
    let set2 = encode_req(2, SettingsAction::SetSound(false));
    assert_eq!(
        app.observe_frame(PollKind::SettingsReply, Some(&set2), &mut p),
        AppAction::Continue
    );
    let r2 = take_reply(&mut app);
    assert_eq!(r2.status, SettingsStatus::StaleTelemetry);
    assert_eq!(
        r2.snapshot.guard_flags() & settings::GUARD_TELEMETRY_FRESH,
        0
    );
    assert!(app.store.prefs.enable_beep());
    assert!(!app.telemetry.is_fresh());
    assert!(!app.telemetry.comm_timeout_fault());

    // Four more displaced replies hit the 5-miss comm-timeout fault; 20 total expire cache.
    for seq in 3u8..=21 {
        let req = encode_req(seq, SettingsAction::Get);
        assert_eq!(
            app.observe_frame(PollKind::SettingsReply, Some(&req), &mut p),
            AppAction::Continue
        );
        let response = take_reply(&mut app);
        assert_eq!(
            response.snapshot.guard_flags() & settings::GUARD_FAULT_ACTIVE != 0,
            seq >= 6
        );
        assert_eq!(app.telemetry.comm_timeout_fault(), seq >= 6);
    }
    assert!(app.telemetry.current().is_none());

    // 2. Repeated observe_frame(PollKind::Telemetry, ...) while pending_settings is already queued.
    let mut p2 = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app2 = App::new(&mut p2);
    assert_eq!(app2.step(&mut p2, &mut rx), AppAction::Continue);
    let kind = app2.next_poll_request().kind();
    assert_eq!(
        app2.observe_frame(kind, Some(&get1), &mut p2),
        AppAction::Continue
    );
    assert!(app2.telemetry.is_fresh());
    assert_eq!(
        app2.observe_frame(kind, Some(&set2), &mut p2),
        AppAction::Continue
    );
    let r = take_reply(&mut app2);
    assert_eq!(r.status, SettingsStatus::StaleTelemetry);
    assert!(app2.store.prefs.enable_beep());

    // 3. Before any VESC reply (so immediate_fault_kill is inactive), a manual hold still
    // reaches AppAction::Shutdown via Shutdown::update under consecutive settings requests.
    let mut p3 = Mock::default();
    let mut app3 = App::new(&mut p3);
    p3.button = false;
    assert_eq!(app3.step(&mut p3, &mut rx), AppAction::Continue);
    p3.button = true;
    let mut req_buf = [0u8; 24];
    let get = encode_req(10, SettingsAction::Get);
    req_buf[..get.len()].copy_from_slice(&get);
    p3.reply = Some(req_buf);
    let mut shut_down = false;
    for _ in 0..40 {
        if app3.step(&mut p3, &mut rx) == AppAction::Shutdown {
            shut_down = true;
            break;
        }
    }
    assert!(
        shut_down,
        "manual hold must finish under consecutive settings requests"
    );
}

#[test]
fn malformed_settings_prefix_frames_age_freshness_and_allow_shutdown() {
    use lcm_protocol::settings;

    let mut bad = [0u8; settings::REQUEST_FRAME_LEN];
    bad[2..7].copy_from_slice(&settings::FRAME_PREFIX);
    bad[7] = settings::PROTOCOL_VERSION << 4;
    bad[8] = 6;
    bad[9] = settings::SettingsOp::SetDutyAlarm.id();
    bad[10] = 75;
    assert!(seal_short_frame(&mut bad));
    let mut bad_buf = [0u8; 24];
    bad_buf[..bad.len()].copy_from_slice(&bad);

    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut rx = [0; lcm_core::MAX_FRAME];
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(app.telemetry.is_fresh());

    // Repeated malformed prefix frames age freshness, trip comm timeout, and expire cache.
    p.reply = Some(bad_buf);
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(app.telemetry.is_fresh());
    assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    assert!(!app.telemetry.is_fresh());
    for _ in 0..4 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert!(app.telemetry.comm_timeout_fault());
    for _ in 0..15 {
        assert_eq!(app.step(&mut p, &mut rx), AppAction::Continue);
    }
    assert!(app.telemetry.current().is_none());

    // Before any VESC reply, a manual hold still completes under malformed prefix frames.
    let mut p2 = Mock::default();
    let mut app2 = App::new(&mut p2);
    p2.button = false;
    assert_eq!(app2.step(&mut p2, &mut rx), AppAction::Continue);
    p2.button = true;
    p2.reply = Some(bad_buf);
    let mut shut_down = false;
    for _ in 0..40 {
        if app2.step(&mut p2, &mut rx) == AppAction::Shutdown {
            shut_down = true;
            break;
        }
    }
    assert!(
        shut_down,
        "manual hold must finish under malformed settings prefix frames"
    );
}
