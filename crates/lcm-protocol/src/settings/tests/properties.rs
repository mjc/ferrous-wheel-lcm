extern crate alloc;
use alloc::vec;
use alloc::vec::Vec;

use proptest::prelude::*;
use vesc_protocol::parse_short_frame;

use super::*;

fn action_strategy() -> impl Strategy<Value = SettingsAction> {
    prop_oneof![
        Just(SettingsAction::Get),
        (0..HEADLIGHT_PRESET_COUNT).prop_map(SettingsAction::SetBrightness),
        (0..EFFECT_COUNT).prop_map(SettingsAction::SetBarEffect),
        (0..EFFECT_COUNT).prop_map(|v| SettingsAction::PreviewBarEffect(Some(v))),
        Just(SettingsAction::PreviewBarEffect(None)),
        prop::sample::select(DUTY_ALARM_STOPS.to_vec()).prop_map(SettingsAction::SetDutyAlarm),
        any::<bool>().prop_map(SettingsAction::SetIdleTimeout),
        any::<bool>().prop_map(SettingsAction::SetLights),
        any::<bool>().prop_map(SettingsAction::SetSound),
        any::<u8>().prop_map(SettingsAction::SetPersonalColor),
        any::<u8>().prop_map(SettingsAction::PreviewPersonalColor),
    ]
}

fn request_strategy() -> impl Strategy<Value = SettingsRequest> {
    (any::<u8>(), action_strategy()).prop_map(|(seq, action)| SettingsRequest { seq, action })
}

fn status_strategy() -> impl Strategy<Value = SettingsStatus> {
    prop::sample::select(vec![
        SettingsStatus::Ok,
        SettingsStatus::NotStationary,
        SettingsStatus::StaleTelemetry,
        SettingsStatus::Locked,
        SettingsStatus::PadsActive,
        SettingsStatus::MenuActive,
        SettingsStatus::FaultActive,
        SettingsStatus::InvalidValue,
        SettingsStatus::SaveFailed,
    ])
}

fn valid_snapshot_strategy() -> impl Strategy<Value = SettingsSnapshot> {
    (
        any::<u8>(),
        0..=PREF_FLAGS_MASK,
        0..HEADLIGHT_PRESET_COUNT,
        0..=100u8,
        0..EFFECT_COUNT,
        0..EFFECT_COUNT,
        DUTY_ALARM_MIN..=DUTY_ALARM_MAX,
        any::<u8>(),
    )
        .prop_map(
            |(
                guard_flags,
                pref_flags,
                headlight_preset,
                headlight_brightness,
                idle_effect,
                ride_effect,
                duty_alert_pct,
                personal_color_hue,
            )| SettingsSnapshot {
                guard_flags,
                pref_flags,
                headlight_preset,
                headlight_brightness,
                idle_effect,
                ride_effect,
                duty_alert_pct,
                personal_color_hue,
            },
        )
}

fn any_snapshot_strategy() -> impl Strategy<Value = SettingsSnapshot> {
    (
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
    )
        .prop_map(
            |(
                guard_flags,
                pref_flags,
                headlight_preset,
                headlight_brightness,
                idle_effect,
                ride_effect,
                duty_alert_pct,
                personal_color_hue,
            )| SettingsSnapshot {
                guard_flags,
                pref_flags,
                headlight_preset,
                headlight_brightness,
                idle_effect,
                ride_effect,
                duty_alert_pct,
                personal_color_hue,
            },
        )
}

fn response_strategy() -> impl Strategy<Value = SettingsResponse> {
    (any::<u8>(), status_strategy(), valid_snapshot_strategy()).prop_map(
        |(seq, status, snapshot)| SettingsResponse {
            seq,
            status,
            snapshot,
        },
    )
}

fn model_is_valid_snapshot(snap: &SettingsSnapshot) -> bool {
    (snap.pref_flags & !0x1f) == 0
        && snap.headlight_preset <= 3
        && snap.headlight_brightness <= 100
        && snap.idle_effect <= 24
        && snap.ride_effect <= 24
        && (70..=95).contains(&snap.duty_alert_pct)
}

fn model_action_from_raw(op: u8, value: u8) -> Option<SettingsAction> {
    match (op, value) {
        (0, 0) => Some(SettingsAction::Get),
        (1, 0..=3) => Some(SettingsAction::SetBrightness(value)),
        (2, 0..=24) => Some(SettingsAction::SetBarEffect(value)),
        (2, 0x80..=0x98) => Some(SettingsAction::PreviewBarEffect(Some(value & 0x7f))),
        (2, 0xff) => Some(SettingsAction::PreviewBarEffect(None)),
        (3, 70 | 80 | 90 | 95) => Some(SettingsAction::SetDutyAlarm(value)),
        (4, 0) => Some(SettingsAction::SetIdleTimeout(false)),
        (4, 1) => Some(SettingsAction::SetIdleTimeout(true)),
        (5, 0) => Some(SettingsAction::SetLights(false)),
        (5, 1) => Some(SettingsAction::SetLights(true)),
        (6, 0) => Some(SettingsAction::SetSound(false)),
        (6, 1) => Some(SettingsAction::SetSound(true)),
        (7, hue) => Some(SettingsAction::SetPersonalColor(hue)),
        (8, hue) => Some(SettingsAction::PreviewPersonalColor(hue)),
        _ => None,
    }
}

fn model_short_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(0x02);
    out.push(u8::try_from(payload.len()).unwrap());
    out.extend_from_slice(payload);
    let crc_val = crate::crc(payload);
    out.extend_from_slice(&crc_val.to_be_bytes());
    out.push(0x03);
    out
}

proptest! {
    #[test]
    fn action_from_raw_matches_spec_and_roundtrips(op in any::<u8>(), value in any::<u8>()) {
        let expected = model_action_from_raw(op, value);
        let actual = SettingsAction::from_raw(op, value);
        prop_assert_eq!(actual, expected);
        if let Some(action) = actual {
            let (enc_op, enc_val) = action.to_raw();
            prop_assert_eq!((enc_op.id(), enc_val), (op, value));
        }
    }

    #[test]
    fn snapshot_is_valid_matches_domain_model(snap in any_snapshot_strategy()) {
        prop_assert_eq!(snap.is_valid(), model_is_valid_snapshot(&snap));
    }

    #[test]
    fn request_frame_matches_independent_wire_model_and_roundtrips(req in request_strategy()) {
        let (op, val) = req.action.to_raw();
        let mut expected_payload = Vec::with_capacity(REQUEST_PAYLOAD_LEN);
        expected_payload.extend_from_slice(&FRAME_PREFIX);
        expected_payload.extend_from_slice(&[0x10, req.seq, op.id(), val]);
        let expected_frame = model_short_frame(&expected_payload);

        let mut frame = [0u8; REQUEST_FRAME_LEN];
        prop_assert!(encode_request_into(req, &mut frame));
        prop_assert_eq!(frame.as_slice(), expected_frame.as_slice());
        let payload = parse_short_frame(&frame).unwrap();
        prop_assert_eq!(decode_request_payload(payload), Some(req));
        // Cross-decoder isolation.
        prop_assert_eq!(decode_response_payload(payload), None);
        prop_assert_eq!(crate::update::decode_request_payload(payload), None);
    }

    #[test]
    fn request_single_bit_corruption_at_any_byte_fails_decode(
        req in request_strategy(),
        byte_idx in 0..REQUEST_FRAME_LEN,
        bit in 0..8u8,
    ) {
        let mut frame = [0u8; REQUEST_FRAME_LEN];
        prop_assert!(encode_request_into(req, &mut frame));
        frame[byte_idx] ^= 1u8 << bit;
        prop_assert_eq!(parse_short_frame(&frame).and_then(decode_request_payload), None);
    }

    #[test]
    fn request_rejects_invalid_domains_prefix_and_kind(
        seq in any::<u8>(),
        op in any::<u8>(),
        val in any::<u8>(),
        bad_kind in any::<u8>().prop_filter("must differ from KIND_REQUEST", |&k| k != KIND_REQUEST),
        prefix_idx in 0..5usize,
        prefix_xor in 1..=u8::MAX,
    ) {
        if model_action_from_raw(op, val).is_none() {
            let mut p = [0u8; REQUEST_PAYLOAD_LEN];
            p[..5].copy_from_slice(&FRAME_PREFIX);
            p[5] = KIND_REQUEST;
            p[6] = seq;
            p[7] = op;
            p[8] = val;
            let frame = model_short_frame(&p);
            prop_assert_eq!(decode_request_payload(&p), None);
            prop_assert_eq!(parse_short_frame(&frame).and_then(decode_request_payload), None);
        }

        let mut wrong_kind = [0u8; REQUEST_PAYLOAD_LEN];
        wrong_kind[..5].copy_from_slice(&FRAME_PREFIX);
        wrong_kind[5] = bad_kind;
        wrong_kind[6] = seq;
        prop_assert_eq!(decode_request_payload(&wrong_kind), None);

        let mut wrong_prefix = [0u8; REQUEST_PAYLOAD_LEN];
        wrong_prefix[..5].copy_from_slice(&FRAME_PREFIX);
        wrong_prefix[prefix_idx] ^= prefix_xor;
        wrong_prefix[5] = KIND_REQUEST;
        wrong_prefix[6] = seq;
        prop_assert_eq!(decode_request_payload(&wrong_prefix), None);
    }

    #[test]
    fn response_frame_matches_independent_wire_model_and_roundtrips(resp in response_strategy()) {
        let s = resp.snapshot;
        let mut expected_payload = Vec::with_capacity(RESPONSE_PAYLOAD_LEN);
        expected_payload.extend_from_slice(&FRAME_PREFIX);
        expected_payload.extend_from_slice(&[
            0x11,
            resp.seq,
            resp.status.id(),
            s.guard_flags,
            s.pref_flags,
            s.headlight_preset,
            s.headlight_brightness,
            s.idle_effect,
            s.ride_effect,
            s.duty_alert_pct,
            s.personal_color_hue,
        ]);
        let expected_frame = model_short_frame(&expected_payload);

        let mut frame = [0u8; RESPONSE_FRAME_LEN];
        prop_assert!(encode_response_into(resp, &mut frame));
        prop_assert_eq!(frame.as_slice(), expected_frame.as_slice());

        let payload = parse_short_frame(&frame).unwrap();
        prop_assert_eq!(decode_response_payload(payload), Some(resp));
        // Cross-decoder isolation.
        prop_assert_eq!(decode_request_payload(payload), None);
        prop_assert_eq!(crate::update::decode_request_payload(payload), None);
    }

    #[test]
    fn response_rejects_invalid_snapshots(
        seq in any::<u8>(),
        status in status_strategy(),
        snap in any_snapshot_strategy(),
    ) {
        let mut payload = [0u8; RESPONSE_PAYLOAD_LEN];
        payload[..5].copy_from_slice(&FRAME_PREFIX);
        payload[5] = KIND_RESPONSE;
        payload[6] = seq;
        payload[7] = status.id();
        payload[8] = snap.guard_flags;
        payload[9] = snap.pref_flags;
        payload[10] = snap.headlight_preset;
        payload[11] = snap.headlight_brightness;
        payload[12] = snap.idle_effect;
        payload[13] = snap.ride_effect;
        payload[14] = snap.duty_alert_pct;
        payload[15] = snap.personal_color_hue;

        let resp = SettingsResponse {
            seq,
            status,
            snapshot: snap,
        };
        let mut out = [0u8; RESPONSE_FRAME_LEN];
        if model_is_valid_snapshot(&snap) {
            prop_assert!(encode_response_into(resp, &mut out));
            prop_assert_eq!(decode_response_payload(&payload), Some(resp));
        } else {
            prop_assert!(!encode_response_into(resp, &mut out));
            let normalized = SettingsSnapshot {
                idle_effect: match snap.idle_effect {
                    25 => 23,
                    26 => 24,
                    other => other,
                },
                ride_effect: match snap.ride_effect {
                    25 => 23,
                    26 => 24,
                    other => other,
                },
                ..snap
            };
            let expected = model_is_valid_snapshot(&normalized).then_some(SettingsResponse {
                seq,
                status,
                snapshot: normalized,
            });
            prop_assert_eq!(decode_response_payload(&payload), expected);
        }
    }

    #[test]
    fn response_rejects_bad_status_kind_and_prefix(
        seq in any::<u8>(),
        status in status_strategy(),
        snap in valid_snapshot_strategy(),
        bad_status in 9..=u8::MAX,
        bad_kind in any::<u8>().prop_filter("must differ from KIND_RESPONSE", |&k| k != KIND_RESPONSE),
        prefix_idx in 0..5usize,
        prefix_xor in 1..=u8::MAX,
    ) {
        let mut payload = [0u8; RESPONSE_PAYLOAD_LEN];
        payload[..5].copy_from_slice(&FRAME_PREFIX);
        payload[5] = KIND_RESPONSE;
        payload[6] = seq;
        payload[7] = status.id();
        payload[8] = snap.guard_flags;
        payload[9] = snap.pref_flags;
        payload[10] = snap.headlight_preset;
        payload[11] = snap.headlight_brightness;
        payload[12] = snap.idle_effect;
        payload[13] = snap.ride_effect;
        payload[14] = snap.duty_alert_pct;
        payload[15] = snap.personal_color_hue;

        let mut bad_stat = payload;
        bad_stat[7] = bad_status;
        prop_assert_eq!(decode_response_payload(&bad_stat), None);

        let mut wrong_kind = payload;
        wrong_kind[5] = bad_kind;
        prop_assert_eq!(decode_response_payload(&wrong_kind), None);

        let mut wrong_prefix = payload;
        wrong_prefix[prefix_idx] ^= prefix_xor;
        prop_assert_eq!(decode_response_payload(&wrong_prefix), None);
    }

    #[test]
    fn arbitrary_bytes_never_panic_settings_decoders(
        bytes in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
        let _ = decode_request_payload(&bytes);
        let _ = parse_short_frame(&bytes).and_then(decode_request_payload);
        let _ = decode_response_payload(&bytes);
    }
}

#[test]
fn legacy_effect_ids_map_eddy_and_weld_on_decode() {
    let mut payload = [0u8; RESPONSE_PAYLOAD_LEN];
    payload[..5].copy_from_slice(&FRAME_PREFIX);
    payload[5] = KIND_RESPONSE;
    payload[6] = 7;
    payload[7] = SettingsStatus::Ok.id();
    payload[8] = GUARD_CAN_WRITE | GUARD_PREFS_SAVED;
    payload[9] = PREF_FLAGS_MASK;
    payload[10] = 0;
    payload[11] = 100;
    payload[12] = 25;
    payload[13] = 26;
    payload[14] = 80;
    payload[15] = 42;

    let decoded = decode_response_payload(&payload).expect("legacy 25/26 should decode");
    assert_eq!(decoded.snapshot.idle_effect, 23);
    assert_eq!(decoded.snapshot.ride_effect, 24);
    assert_eq!(decoded.snapshot.personal_color_hue, 42);

    let legacy = decode_response_payload(&payload[..LEGACY_RESPONSE_PAYLOAD_LEN])
        .expect("15-byte legacy 25/26 should decode");
    assert_eq!(legacy.snapshot.idle_effect, 23);
    assert_eq!(legacy.snapshot.ride_effect, 24);
    assert_eq!(legacy.snapshot.personal_color_hue, 0);

    payload[12] = 27;
    assert_eq!(decode_response_payload(&payload), None);
}
