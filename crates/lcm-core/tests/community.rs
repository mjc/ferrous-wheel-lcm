//! Wire fixtures use the stock Refloat poll layout and independent CRC-16/XMODEM values.
use lcm_core::{
    Display, FootpadState, LCM_COMMAND_EXTERNAL_SHUTDOWN_STATUS, LCM_COMMAND_ID, LcmBrightness,
    Link, MAX_FRAME, Motion, Percent, ReceiveStatus, RefloatState, Source, Telemetry,
    UNIVERSAL_LCM_POLL_FRAME, VALUES_SETUP_SELECTIVE_MASK, VALUES_SETUP_SELECTIVE_REQUEST_FRAME,
    is_external_shutdown_payload,
};
use refloat_protocol::{LCM_POLL_HEADER, encode_lcm_poll_frame};
use std::num::NonZeroU8;
use vesc_protocol::comm::{COMM_CUSTOM_APP_DATA, COMM_GET_VALUES, COMM_GET_VALUES_SETUP_SELECTIVE};
use vesc_protocol::telemetry::{IMU_ROLL_PITCH_REQUEST_FRAME, VALUES_REQUEST_FRAME};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Error {
    Frame,
    Payload,
    Unexpected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reply {
    Disabled,
    Sample(Telemetry),
}

fn receive_frame(link: &mut Link, frame: &[u8]) -> Result<Option<Telemetry>, Error> {
    if frame.len() > MAX_FRAME {
        return Err(Error::Frame);
    }
    let body = vesc_protocol::parse_short_frame(frame).ok_or(Error::Frame)?;
    let mut out = None;
    match link.receive_body_into(body, &mut out) {
        ReceiveStatus::Sample => Ok(out),
        ReceiveStatus::Disabled => Ok(None),
        ReceiveStatus::Error => Err(Error::Unexpected),
    }
}

fn decode(frame: &[u8]) -> Result<Reply, Error> {
    if frame.len() > MAX_FRAME {
        return Err(Error::Frame);
    }
    let body = vesc_protocol::parse_short_frame(frame).ok_or(Error::Frame)?;
    let mut link = Link::default();
    if matches!(
        body.first(),
        Some(&COMM_GET_VALUES | &COMM_GET_VALUES_SETUP_SELECTIVE)
    ) {
        link.expect_settings_telemetry();
    } else {
        let _ = link.request_universal();
    }
    let mut out = None;
    match link.receive_body_into(body, &mut out) {
        ReceiveStatus::Sample => Ok(Reply::Sample(out.ok_or(Error::Payload)?)),
        ReceiveStatus::Disabled => Ok(Reply::Disabled),
        ReceiveStatus::Error => Err(Error::Payload),
    }
}

fn decode_values_selective(body: &[u8]) -> Result<(Telemetry, Option<Percent>), Error> {
    let mut link = Link::default();
    link.expect_settings_telemetry();
    let mut out = None;
    if link.receive_body_into(body, &mut out) != ReceiveStatus::Sample {
        return Err(Error::Payload);
    }
    Ok((out.ok_or(Error::Payload)?, link.last_vesc_battery_pct()))
}

fn status_bar_with_options(
    percent: Percent,
    t: &Telemetry,
    bar_intensity: u8,
    duty_alarm_pct: u8,
    pad_color_rgb: Option<[u8; 3]>,
    slow_ride_battery: bool,
    pixels: &mut [[u8; 3]; lcm_core::anim::BAR_PIXELS],
) {
    if let Some(threshold) = lcm_core::prefs::DutyAlertThreshold::try_new(duty_alarm_pct)
        && let Some(duty) = Display::high_duty_override(t.motion, Some(threshold))
    {
        Display::paint_duty_bar(duty, threshold, bar_intensity, pixels);
        return;
    }
    if !t.pads.is_clear()
        && let Some(scale) = Display::footpad_fade_scale(t.motion, t.erpm)
        && let Some(footpads) = Display::footpad_bar(t, scale, bar_intensity, pad_color_rgb)
    {
        footpads.paint(pixels);
        return;
    }
    Display::paint_battery_bar(percent, t, bar_intensity, slow_ride_battery, pixels);
}

const RUN: [u8; 20] = [
    2, 15, 36, 101, 24, 177, 0, 91, 251, 46, 255, 249, 2, 88, 90, 15, 50, 100, 15, 3,
];
const DISABLED: [u8; 8] = [2, 3, 36, 101, 24, 61, 224, 3];

/// Independent bitwise CRC-16/XMODEM (poly `0x1021`, init `0x0000`).
fn crc16_xmodem(payload: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in payload {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![2, payload.len() as u8];
    out.extend(payload);
    out.extend(crc16_xmodem(payload).to_be_bytes());
    out.push(3);
    out
}

#[test]
fn stock_poll_is_big_endian_and_preserves_handtest() {
    let Ok(Reply::Sample(t)) = decode(&RUN) else {
        panic!()
    };
    assert_eq!(
        t.source,
        Source::Refloat {
            state: lcm_core::RefloatState::Running,
            handtest: true,
            brightness: Some(LcmBrightness::parse([90, 15, 50]).unwrap()),
        }
    );
    assert_eq!(
        t.motion,
        Motion::Riding {
            duty: 91,
            inverted: false
        }
    );
    assert_eq!(
        (t.erpm, t.input_current.as_centiamps(), t.decivolts.get()),
        (-1234, -700, 600)
    );
    assert_eq!(t.pads, FootpadState::Both);
    assert_eq!(
        t.brightness(),
        Some(LcmBrightness::parse([90, 15, 50]).unwrap())
    );
    assert_eq!(decode(&DISABLED), Ok(Reply::Disabled));
}

#[test]
fn full_relay_capacity_has_no_command_side_effects() {
    for relay_len in [0usize, 1, 64] {
        let mut payload = RUN[2..17].to_vec();
        payload.extend(std::iter::repeat_n(0xff, relay_len));
        let full = frame(&payload);
        if relay_len == 64 {
            assert_eq!(full.len(), MAX_FRAME);
        }
        assert_eq!(decode(&full), decode(&RUN));
    }
    let mut over = RUN[2..17].to_vec();
    over.extend([0xff; 65]);
    assert!(decode(&frame(&over)).is_err());
    assert!(decode(&frame(&[36, 101, 26, 1, 2, 3])).is_err());
}

#[test]
fn reject_partial_corrupt_or_extra_bytes() {
    for n in 0..RUN.len() {
        assert!(decode(&RUN[..n]).is_err());
        let mut bad = RUN;
        bad[n] ^= 1;
        assert!(decode(&bad).is_err());
    }
    for n in (4..12).chain(13..15) {
        assert!(decode(&frame(&RUN[2..2 + n])).is_err());
    }
    assert!(decode(&[&RUN[..], &[0]].concat()).is_err());
    let mut bad = RUN[2..17].to_vec();
    bad[12] = 101;
    assert!(decode(&frame(&bad)).is_err());
}

#[test]
fn universal_profile_polls_with_fwlcm_identity_without_a_tx_buffer() {
    let mut link = Link::default();
    let mut payload = LCM_POLL_HEADER.to_vec();
    payload.extend(b"FWLCM_0_1_0\0");
    assert_eq!(link.request_universal(), frame(&payload));
    receive_frame(&mut link, &RUN).unwrap();
    assert_eq!(link.request_universal(), DISABLED);
    assert!(size_of::<Link>() <= 4);
}

#[test]
fn detect_external_mode_and_reprobe_after_fallback() {
    let mut link = Link::default();
    let id = UNIVERSAL_LCM_POLL_FRAME;
    assert_eq!(link.request_universal(), id);
    receive_frame(&mut link, &RUN).unwrap().unwrap();
    assert_eq!(link.request_universal(), DISABLED);
    assert_eq!(receive_frame(&mut link, &DISABLED), Ok(None));
    assert_eq!(
        link.request_universal(),
        VALUES_SETUP_SELECTIVE_REQUEST_FRAME
    );
    assert!(receive_frame(&mut link, &RUN).is_err());
    assert!((0..50).any(|_| link.request_universal() == id));
    assert!(receive_frame(&mut link, &RUN).unwrap().is_some());
    assert_eq!(link.request_universal(), DISABLED);
}

#[test]
fn no_reply_eventually_polls_vesc_and_rejects_late_replies() {
    let mut link = Link::default();
    assert!(receive_frame(&mut link, &RUN).is_err());
    assert!((0..10).any(|_| link.request_universal() == VALUES_SETUP_SELECTIVE_REQUEST_FRAME));
    let mut p = [0; 74];
    p[0] = COMM_GET_VALUES;
    p[9..13].copy_from_slice(&(-230i32).to_be_bytes());
    p[21..23].copy_from_slice(&(-875i16).to_be_bytes());
    p[23..27].copy_from_slice(&(-72000i32).to_be_bytes());
    p[27..29].copy_from_slice(&621i16.to_be_bytes());
    p[53] = 8;
    assert!(decode(&frame(&p[..28])).is_err());
    let t = receive_frame(&mut link, &frame(&p)).unwrap().unwrap();
    assert_eq!(link.last_vesc_battery_pct(), None);
    assert_eq!(t.source, Source::Vesc);
    assert_eq!(
        t.motion,
        Motion::Riding {
            duty: 87,
            inverted: false
        }
    );
    assert_eq!(
        (
            t.erpm,
            t.input_current.as_centiamps(),
            t.decivolts.get(),
            t.fault
        ),
        (-72000, -230, 621, NonZeroU8::new(8))
    );
    assert!(receive_frame(&mut link, &frame(&p)).is_err());
}

#[test]
fn sdk_request_frames_match_golden_bytes() {
    assert_eq!(VALUES_REQUEST_FRAME, [2, 1, 4, 64, 132, 3]);
    assert_eq!(
        VALUES_SETUP_SELECTIVE_REQUEST_FRAME,
        [2, 5, 51, 0, 1, 1, 184, 192, 238, 3]
    );
    assert_eq!(
        IMU_ROLL_PITCH_REQUEST_FRAME,
        [2, 3, 65, 0, 3, 0x1a, 0xfe, 3]
    );
    assert_eq!(encode_lcm_poll_frame::<8>(b""), DISABLED);
    assert_eq!(
        encode_lcm_poll_frame::<20>(b"PintV_0_1_0\0"),
        [
            2, 15, 36, 101, 24, 80, 105, 110, 116, 86, 95, 48, 95, 49, 95, 48, 0, 73, 242, 3,
        ]
    );
    assert_eq!(
        encode_lcm_poll_frame::<19>(b"Atom_0_1_0\0"),
        [
            2, 14, 36, 101, 24, 65, 116, 111, 109, 95, 48, 95, 49, 95, 48, 0, 60, 111, 3,
        ]
    );
}

proptest::proptest! {
    #[test]
    fn arbitrary_short_packets_never_panic(data in proptest::collection::vec(proptest::prelude::any::<u8>(),0..100)) {
        let _ = decode(&data);
        let _ = decode(&frame(&data));
    }

    #[test]
    fn sealed_refloat_polls_roundtrip_and_reject_oversized_relay(
        raw_state in 0u8..16,
        pad_bits in 0u8..4,
        handtest in proptest::prelude::any::<bool>(),
        fault in proptest::prelude::any::<u8>(),
        raw_level in 0u8..=180,
        erpm in proptest::prelude::any::<i16>(),
        amps in proptest::prelude::any::<i16>(),
        dv in 1i16..=i16::MAX,
        brightness in proptest::option::of(proptest::array::uniform3(0u8..=100)),
        relay in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..=64),
    ) {
        let state = RefloatState::from_nibble(raw_state).expect("state");
        let pads = FootpadState::from_wire_id(pad_bits).expect("pads");
        let is_riding = Motion::decode(state, 0).is_ok_and(|m| matches!(m, Motion::Riding { .. }));
        let level = if is_riding { raw_level.min(100) } else { raw_level };
        let expected_motion = Motion::decode(state, level).expect("valid motion");

        let flags = raw_state | (pad_bits << 4) | (u8::from(handtest) << 7);
        let mut payload = LCM_POLL_HEADER.to_vec();
        payload.extend([flags, fault, level]);
        payload.extend(erpm.to_be_bytes());
        payload.extend(amps.to_be_bytes());
        payload.extend(dv.to_be_bytes());
        let expected_brightness = brightness.map(|b| {
            payload.extend(b);
            payload.extend(&relay);
            LcmBrightness::parse(b).expect("valid brightness")
        });

        let sealed = frame(&payload);
        let Reply::Sample(t) = decode(&sealed).expect("valid poll") else {
            return Err(proptest::test_runner::TestCaseError::fail("expected sample"));
        };
        proptest::prop_assert_eq!(t.source, Source::Refloat { state, handtest, brightness: expected_brightness });
        proptest::prop_assert_eq!(t.motion, expected_motion);
        proptest::prop_assert_eq!(t.pads, pads);
        proptest::prop_assert_eq!(t.fault, NonZeroU8::new(fault));
        proptest::prop_assert_eq!(t.erpm, i32::from(erpm));
        proptest::prop_assert_eq!(t.input_current.as_centiamps(), i32::from(amps) * 100);
        proptest::prop_assert_eq!(t.decivolts.get(), dv.cast_unsigned());
        proptest::prop_assert_eq!(t.brightness(), expected_brightness);

        if brightness.is_some() && relay.len() == 64 {
            proptest::prop_assert_eq!(sealed.len(), MAX_FRAME);
            payload.push(0xaa);
            proptest::prop_assert!(decode(&frame(&payload)).is_err());
        }
    }
}

#[test]
fn reverse_duty_and_headlight_dir() {
    let mut display = lcm_core::Display::default();
    let mut body = RUN[2..17].to_vec();
    let mut pixels = [[0u8; 3]; lcm_core::anim::BAR_PIXELS];
    for (level, count) in [(69, 0), (70, 7), (89, 8), (90, 9), (100, 10)] {
        body[5] = level;
        let Ok(Reply::Sample(t)) = decode(&frame(&body)) else {
            panic!()
        };
        assert_eq!(display.headlight_dir(&t), lcm_core::HeadlightDir::Reverse);
        let pct = Percent::try_new(80).unwrap();
        status_bar_with_options(pct, &t, 127, 90, None, false, &mut pixels);
        assert_eq!(pixels.iter().filter(|&&p| p != [0; 3]).count(), count);
    }
}

#[test]
fn idle_lift_and_contacts() {
    let mut display = lcm_core::Display::default();
    let mut body = RUN[2..17].to_vec();
    body[3] = 0x1b;
    let mut pixels = [[0u8; 3]; lcm_core::anim::BAR_PIXELS];
    for (pitch, dir) in [
        (75, lcm_core::HeadlightDir::Forward),
        (76, lcm_core::HeadlightDir::Off),
        (90, lcm_core::HeadlightDir::Off),
        (104, lcm_core::HeadlightDir::Off),
        (105, lcm_core::HeadlightDir::Forward),
    ] {
        body[5] = pitch;
        let Ok(Reply::Sample(t)) = decode(&frame(&body)) else {
            panic!()
        };
        assert_eq!(display.headlight_dir(&t), dir);
        let pct = Percent::try_new(80).unwrap();
        status_bar_with_options(pct, &t, 127, 90, None, false, &mut pixels);
        assert_eq!(pixels[..5], [[0, 127, 127]; 5]);
        assert_eq!(pixels[5..], [[0; 3]; 5]);
    }
}

#[test]
fn low_pack_remains_visible_on_a_quiet_ride() {
    let mut body = RUN[2..17].to_vec();
    body[5] = 40;
    body[10..12].copy_from_slice(&450u16.to_be_bytes());
    let Ok(Reply::Sample(t)) = decode(&frame(&body)) else {
        panic!()
    };
    let mut pixels = [[0u8; 3]; lcm_core::anim::BAR_PIXELS];
    let pct = Percent::try_new(0).unwrap();
    status_bar_with_options(pct, &t, 127, 90, None, false, &mut pixels);
    assert_eq!(pixels[0], [127, 0, 0]);
    assert_eq!(pixels[1..], [[0; 3]; 9]);
}

#[test]
fn fallback_slots_are_counted_by_requests_and_a_good_probe_resets_misses() {
    let mut link = Link::default();
    let identity = link.request_universal();
    assert_ne!(identity, &VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_ne!(identity, &DISABLED);
    for _ in 0..2 {
        assert_eq!(link.request_universal(), identity);
    }

    let mut values_payload = [0; 54];
    values_payload[0] = COMM_GET_VALUES;
    values_payload[27..29].copy_from_slice(&600_i16.to_be_bytes());
    let values_reply = frame(&values_payload);
    for slot in 0..49 {
        assert_eq!(
            link.request_universal(),
            VALUES_SETUP_SELECTIVE_REQUEST_FRAME,
            "fallback slot {slot}"
        );
        // A late disabled reply must not consume the VESC request or restart fallback.
        assert_eq!(receive_frame(&mut link, &DISABLED), Err(Error::Unexpected));
        let sample = receive_frame(&mut link, &values_reply).unwrap().unwrap();
        assert_eq!(sample.source, Source::Vesc);
    }

    assert_eq!(link.request_universal(), identity);
    let mut corrupt = RUN;
    corrupt[18] ^= 1;
    assert_eq!(receive_frame(&mut link, &corrupt), Err(Error::Frame));
    assert!(receive_frame(&mut link, &RUN).unwrap().is_some());
    assert_eq!(receive_frame(&mut link, &RUN), Err(Error::Unexpected));

    for _ in 0..3 {
        assert_eq!(link.request_universal(), DISABLED);
    }
    assert_eq!(
        link.request_universal(),
        VALUES_SETUP_SELECTIVE_REQUEST_FRAME
    );
}

#[test]
fn values_setup_selective_roundtrip_and_link_battery_pct() {
    let make = |mask: u32, curr_in: i32, duty: i16, erpm: i32, dv: i16, batt: i16, fault: u8| {
        let mut p = [0u8; 20];
        p[0] = COMM_GET_VALUES_SETUP_SELECTIVE;
        p[1..5].copy_from_slice(&mask.to_be_bytes());
        p[5..9].copy_from_slice(&curr_in.to_be_bytes());
        p[9..11].copy_from_slice(&duty.to_be_bytes());
        p[11..15].copy_from_slice(&erpm.to_be_bytes());
        p[15..17].copy_from_slice(&dv.to_be_bytes());
        p[17..19].copy_from_slice(&batt.to_be_bytes());
        p[19] = fault;
        p
    };

    let riding = make(
        VALUES_SETUP_SELECTIVE_MASK,
        -230,
        -875,
        -72_000,
        621,
        735,
        8,
    );
    let (sample, pct) = decode_values_selective(&riding).unwrap();
    assert_eq!(sample.source, Source::Vesc);
    assert_eq!(
        sample.motion,
        Motion::Riding {
            duty: 87,
            inverted: false
        }
    );
    assert_eq!(
        (
            sample.erpm,
            sample.input_current.as_centiamps(),
            sample.decivolts.get(),
            sample.fault
        ),
        (-72_000, -230, 621, NonZeroU8::new(8))
    );
    assert_eq!(pct, Percent::try_new(73));
    assert_eq!(decode(&frame(&riding)), Ok(Reply::Sample(sample)));

    // Trailing extension bytes (e.g. optional controller ID) are ignored.
    let mut with_tail = riding.to_vec();
    with_tail.push(42);
    assert_eq!(decode_values_selective(&with_tail), Ok((sample, pct)));

    // Reject invalid command, mask, length, duty, and voltage.
    assert_eq!(decode_values_selective(&riding[..19]), Err(Error::Payload));
    let mut wrong_cmd = riding;
    wrong_cmd[0] = COMM_GET_VALUES;
    assert_eq!(decode_values_selective(&wrong_cmd), Err(Error::Payload));
    assert_eq!(
        decode_values_selective(&make(0x0000_01b8, 0, 0, 0, 600, 500, 0)),
        Err(Error::Payload)
    );
    assert_eq!(
        decode_values_selective(&make(VALUES_SETUP_SELECTIVE_MASK, 0, 1001, 0, 600, 500, 0)),
        Err(Error::Payload)
    );
    assert_eq!(
        decode_values_selective(&make(VALUES_SETUP_SELECTIVE_MASK, 0, -1001, 0, 600, 500, 0)),
        Err(Error::Payload)
    );
    assert_eq!(
        decode_values_selective(&make(VALUES_SETUP_SELECTIVE_MASK, 0, 0, 0, 0, 500, 0)),
        Err(Error::Payload)
    );
    assert_eq!(
        decode_values_selective(&make(VALUES_SETUP_SELECTIVE_MASK, 0, 0, 0, -1, 500, 0)),
        Err(Error::Payload)
    );

    // Out-of-range battery_level yields None without rejecting telemetry.
    assert_eq!(
        decode_values_selective(&make(VALUES_SETUP_SELECTIVE_MASK, 0, 0, 0, 600, -1, 0))
            .unwrap()
            .1,
        None
    );
    assert_eq!(
        decode_values_selective(&make(VALUES_SETUP_SELECTIVE_MASK, 0, 0, 0, 600, 1001, 0))
            .unwrap()
            .1,
        None
    );

    // Link tracks last_vesc_battery_pct across selective, cmd 4, and Refloat replies.
    let mut link = Link::default();
    assert_eq!(link.last_vesc_battery_pct(), None);
    for _ in 0..4 {
        let _ = link.request_universal();
    }
    assert!(receive_frame(&mut link, &frame(&riding)).unwrap().is_some());
    assert_eq!(link.last_vesc_battery_pct(), Percent::try_new(73));

    // Unexpected reply leaves cached battery percentage untouched.
    assert_eq!(
        receive_frame(&mut link, &frame(&riding)),
        Err(Error::Unexpected)
    );
    assert_eq!(link.last_vesc_battery_pct(), Percent::try_new(73));

    assert_eq!(
        link.request_universal(),
        VALUES_SETUP_SELECTIVE_REQUEST_FRAME
    );
    let zero_pct = make(VALUES_SETUP_SELECTIVE_MASK, 0, 0, 0, 600, 0, 0);
    let parked = receive_frame(&mut link, &frame(&zero_pct))
        .unwrap()
        .unwrap();
    assert!(parked.is_stationary_vesc_for_shutdown());
    assert_eq!(link.last_vesc_battery_pct(), Percent::try_new(0));

    assert_eq!(
        link.request_universal(),
        VALUES_SETUP_SELECTIVE_REQUEST_FRAME
    );
    let full_pct = make(VALUES_SETUP_SELECTIVE_MASK, 0, 0, 0, 840, 1000, 0);
    assert!(
        receive_frame(&mut link, &frame(&full_pct))
            .unwrap()
            .is_some()
    );
    assert_eq!(link.last_vesc_battery_pct(), Some(Percent::MAX));

    assert_eq!(
        link.request_universal(),
        VALUES_SETUP_SELECTIVE_REQUEST_FRAME
    );
    let bad_pct = make(VALUES_SETUP_SELECTIVE_MASK, 0, 0, 0, 840, 1001, 0);
    assert!(
        receive_frame(&mut link, &frame(&bad_pct))
            .unwrap()
            .is_some()
    );
    assert_eq!(link.last_vesc_battery_pct(), None);
}

#[test]
fn external_shutdown_payload_and_flywheel_flag() {
    assert!(is_external_shutdown_payload(&[36, 202, 0, 1]));
    assert!(is_external_shutdown_payload(&[
        COMM_CUSTOM_APP_DATA,
        LCM_COMMAND_ID,
        LCM_COMMAND_EXTERNAL_SHUTDOWN_STATUS,
        1
    ]));
    for bad in [
        &[][..],
        &[36, 202, 0],
        &[36, 202, 0, 0],
        &[36, 202, 1, 1],
        &[36, 201, 0, 1],
        &[35, 202, 0, 1],
        &[36, 202, 0, 1, 0],
    ] {
        assert!(
            !is_external_shutdown_payload(bad),
            "unexpected match: {bad:?}"
        );
    }

    let mut flywheel_body = RUN[2..17].to_vec();
    flywheel_body[3] = RefloatState::RunningFlywheel.as_u8();
    let Ok(Reply::Sample(flywheel)) = decode(&frame(&flywheel_body)) else {
        panic!("expected flywheel telemetry");
    };
    assert!(flywheel.is_flywheel());
    assert!(!(flywheel.is_stationary_for_menu() && flywheel.pads.is_clear()));

    let Ok(Reply::Sample(running)) = decode(&RUN) else {
        panic!("expected running telemetry");
    };
    assert!(!running.is_flywheel());
}

#[test]
fn status_bar_erases_old_pixels_and_clears_direction_on_park() {
    let Ok(Reply::Sample(mut sample)) = decode(&RUN) else {
        panic!("expected fixture telemetry");
    };
    let mut display = lcm_core::Display::default();
    let mut pixels = [[9u8; 3]; lcm_core::anim::BAR_PIXELS];

    sample.motion = Motion::Parked { pitch: 0 };
    sample.pads = FootpadState::Right;
    assert_eq!(
        display.headlight_dir(&sample),
        lcm_core::HeadlightDir::Forward
    );
    let pct = Percent::try_new(80).unwrap();
    status_bar_with_options(pct, &sample, 127, 90, None, false, &mut pixels);
    assert_eq!(pixels[..5], [[0; 3]; 5]);
    assert_eq!(pixels[5..], [[0, 127, 127]; 5]);

    sample.motion = Motion::Riding {
        duty: 69,
        inverted: false,
    };
    sample.erpm = -100; // At the deadband edge, preserve the direction set while parked.
    assert_eq!(
        display.headlight_dir(&sample),
        lcm_core::HeadlightDir::Forward
    );
    // At |erpm| = 100 (inside the 250 ERPM footpad hold), right pad stays teal while direction holds.
    status_bar_with_options(pct, &sample, 127, 90, None, false, &mut pixels);
    assert_eq!(pixels[..5], [[0; 3]; 5]);
    assert_eq!(pixels[5..], [[0, 127, 127]; 5]);
}
