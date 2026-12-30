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
