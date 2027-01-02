use super::*;
extern crate alloc;
use alloc::vec;
use alloc::vec::Vec;
use proptest::prelude::*;

// Reference schedule for the discovery model, independent of the firmware encoding.
const PHASE_REFLOAT_UNIDENTIFIED: u8 = 0;
const PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS: u8 = 2;
const PHASE_REFLOAT_IDENTIFIED: u8 = 3;
const PHASE_REFLOAT_IDENTIFIED_MAX_MISS: u8 = 5;
const PHASE_VESC_FALLBACK_MIN: u8 = 6;
const PHASE_VESC_FALLBACK_FULL: u8 = 54;

struct SelectiveFields {
    mask: u32,
    curr_in: i32,
    duty: i16,
    erpm: i32,
    dv: i16,
    batt: u16,
    fault: u8,
}

fn build_selective(fields: SelectiveFields, tail: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(20 + tail.len());
    body.push(COMM_GET_VALUES_SETUP_SELECTIVE);
    body.extend_from_slice(&fields.mask.to_be_bytes());
    body.extend_from_slice(&fields.curr_in.to_be_bytes());
    body.extend_from_slice(&fields.duty.to_be_bytes());
    body.extend_from_slice(&fields.erpm.to_be_bytes());
    body.extend_from_slice(&fields.dv.to_be_bytes());
    body.extend_from_slice(&fields.batt.to_be_bytes());
    body.push(fields.fault);
    body.extend_from_slice(tail);
    body
}

fn seal(body: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(body.len() + 5);
    frame.push(2);
    frame.push(body.len() as u8);
    frame.extend_from_slice(body);
    frame.extend_from_slice(&vesc_protocol::crc16(body).to_be_bytes());
    frame.push(3);
    frame
}

fn valid_refloat_body() -> [u8; 12] {
    [
        COMM_CUSTOM_APP_DATA,
        101,
        24,
        0x0b, // Running/idle safe state, clear pads, no handtest
        0,
        0,
        0,
        0,
        0,
        0,
        0x02,
        0x58,
    ]
}

#[test]
fn standalone_rgb_relay_requires_valid_refloat_telemetry() {
    let mut body = [42; 50];
    body[..12].copy_from_slice(&valid_refloat_body());
    body[12..20].copy_from_slice(&[100, 50, 20, b'R', b'G', b'B', 1, 7]);
    assert_eq!(decode_rgb_relay(&body), Some((7, &[42; 30])));

    for header_byte in 0..3 {
        let mut invalid = body;
        invalid[header_byte] ^= 1;
        assert_eq!(decode_rgb_relay(&invalid), None);
    }
    let mut invalid_flags = body;
    invalid_flags[3] |= 0x40;
    assert_eq!(decode_rgb_relay(&invalid_flags), None);

    for voltage in [0u16, 32_768, u16::MAX] {
        let mut invalid = body;
        invalid[10..12].copy_from_slice(&voltage.to_be_bytes());
        assert_eq!(decode_rgb_relay(&invalid), None);
    }
}

#[derive(Clone, Copy, Debug)]
enum LinkOp {
    RequestUniversal,
    ExpectSettings,
    DeferReprobe,
    ReceiveRefloatSample,
    ReceiveDisabled,
    ReceiveSelective(u16),
    ReceiveCorrupt,
}

fn arb_link_op() -> impl Strategy<Value = LinkOp> {
    prop_oneof![
        Just(LinkOp::RequestUniversal),
        Just(LinkOp::ExpectSettings),
        Just(LinkOp::DeferReprobe),
        Just(LinkOp::ReceiveRefloatSample),
        Just(LinkOp::ReceiveDisabled),
        any::<u16>().prop_map(LinkOp::ReceiveSelective),
        Just(LinkOp::ReceiveCorrupt),
    ]
}

proptest! {
    #[test]
    fn permille_to_percent_matches_division(permille in 0u16..=1000) {
        prop_assert_eq!(permille_to_percent(permille), (permille / 10) as u8);
    }

    #[test]
    fn decode_raw_pct_matches_offset_encoding(raw in any::<u8>()) {
        let expected = raw.checked_sub(1).and_then(Percent::try_new);
        prop_assert_eq!(decode_percent(NonZeroU8::new(raw)), expected);
    }

    #[test]
    fn is_external_shutdown_payload_matches_exact_magic(
        payload in prop::collection::vec(any::<u8>(), 0..10),
    ) {
        prop_assert_eq!(
            is_external_shutdown_payload(&payload),
            payload.as_slice() == [COMM_CUSTOM_APP_DATA, LCM_COMMAND_ID, LCM_COMMAND_EXTERNAL_SHUTDOWN_STATUS, 1]
        );
    }

    #[test]
    fn decode_values_selective_roundtrip_and_battery_parity(
        curr_in in any::<i32>(),
        duty in -1000i16..=1000,
        erpm in any::<i32>(),
        dv in 1i16..=i16::MAX,
        batt in any::<u16>(),
        fault in any::<u8>(),
        tail in prop::collection::vec(any::<u8>(), 0..8),
    ) {
        let body = build_selective(
            SelectiveFields {
                mask: VALUES_SETUP_SELECTIVE_MASK,
                curr_in,
                duty,
                erpm,
                dv,
                batt,
                fault,
            },
            &tail,
        );
        let mut slot = None;
        let pct = decode_values_selective_into(&body, Some(&mut slot)).expect("valid selective");
        let sample = slot.expect("sample populated");
        let expected_pct = (batt <= 1000)
            .then(|| Percent::try_new((batt / 10) as u8).expect("valid pct"));
        let expected_duty = (duty.unsigned_abs() / 10) as u8;
        let expected_motion = if erpm.unsigned_abs() > 100 || curr_in.unsigned_abs() > 100 {
            Motion::Riding { duty: expected_duty, inverted: false }
        } else {
            Motion::Parked { pitch: 0 }
        };

        prop_assert_eq!(pct, expected_pct);
        prop_assert_eq!(decode_values_selective_battery(&body), Some(expected_pct));
        prop_assert_eq!(sample.source, Source::Vesc);
        prop_assert_eq!(sample.motion, expected_motion);
        prop_assert_eq!(sample.erpm, erpm);
        prop_assert_eq!(sample.input_current.as_centiamps(), curr_in);
        prop_assert_eq!(sample.decivolts.get(), dv.cast_unsigned());
        prop_assert_eq!(sample.fault, NonZeroU8::new(fault));

        let mut link = Link::default();
        link.expect_settings_telemetry();
        let mut via_link = None;
        let sealed = seal(&body);
        let body_from_frame = vesc_protocol::parse_short_frame(&sealed).expect("valid short frame");
        prop_assert_eq!(link.receive_body_into(body_from_frame, &mut via_link), ReceiveStatus::Sample);
        prop_assert_eq!(via_link, Some(sample));
        prop_assert_eq!(link.last_vesc_battery_pct(), expected_pct);
    }

    #[test]
    fn decode_values_selective_rejects_invalid_fields(
        mask in any::<u32>(),
        duty in any::<i16>(),
        dv in any::<i16>(),
        batt in any::<u16>(),
        fault in any::<u8>(),
        bad_kind in 0u8..3,
    ) {
        let body = match bad_kind {
            0 => {
                prop_assume!(mask != VALUES_SETUP_SELECTIVE_MASK);
                build_selective(
                    SelectiveFields {
                        mask,
                        curr_in: 0,
                        duty: 0,
                        erpm: 0,
                        dv: 600,
                        batt,
                        fault,
                    },
                    &[],
                )
            }
            1 => {
                prop_assume!(duty.unsigned_abs() > 1000);
                build_selective(
                    SelectiveFields {
                        mask: VALUES_SETUP_SELECTIVE_MASK,
                        curr_in: 0,
                        duty,
                        erpm: 0,
                        dv: 600,
                        batt,
                        fault,
                    },
                    &[],
                )
            }
            _ => {
                prop_assume!(dv <= 0);
                build_selective(
                    SelectiveFields {
                        mask: VALUES_SETUP_SELECTIVE_MASK,
                        curr_in: 0,
                        duty: 0,
                        erpm: 0,
                        dv,
                        batt,
                        fault,
                    },
                    &[],
                )
            }
        };
        let mut slot = None;
        prop_assert_eq!(decode_values_selective_into(&body, Some(&mut slot)), None);
        prop_assert_eq!(slot, None);
        prop_assert_eq!(decode_values_selective_battery(&body), None);
    }

    #[test]
    fn decode_refloat_matches_refloat_protocol(
        flags in any::<u8>(),
        fault in any::<u8>(),
        motion_byte in any::<u8>(),
        erpm in any::<i16>(),
        amps in any::<i16>(),
        dv in any::<u16>(),
        tail in prop::collection::vec(any::<u8>(), 0..69),
    ) {
        let mut body = vec![COMM_CUSTOM_APP_DATA, 101, 24, flags, fault, motion_byte];
        body.extend_from_slice(&erpm.to_be_bytes());
        body.extend_from_slice(&amps.to_be_bytes());
        body.extend_from_slice(&dv.to_be_bytes());
        body.extend_from_slice(&tail);

        let sentinel = Telemetry {
            source: Source::Vesc,
            motion: Motion::Parked { pitch: 0 },
            pads: FootpadState::None,
            fault: None,
            erpm: 123,
            input_current: CentiampCurrent::from_centiamps(456),
            decivolts: Decivolts::try_new(500).expect("valid dv"),
        };
        let mut got = Some(sentinel);
        let mut link = Link::streaming();
        prop_assert_eq!(link.request_universal_kind(), UniversalRequest::IdentifyRefloat);
        let reply = link.receive(&body, &mut got);

        match (decode_lcm_poll_payload(&body), reply) {
            (Err(_), None) => {
                prop_assert_eq!(got, Some(sentinel));
            }
            (Ok(LcmPollReply::Disabled), Some(Reply::Disabled)) => {
                prop_assert_eq!(got, None);
                prop_assert!(link.in_vesc_fallback());
            }
            (Ok(LcmPollReply::Active(sample)), Some(Reply::Sample { telemetry, battery, .. })) => {
                prop_assert_eq!(battery, None);
                let actual = *telemetry;
                let flags = sample.flags();
                prop_assert_eq!(actual.source, Source::Refloat {
                    state: flags.state,
                    handtest: flags.handtest,
                    brightness: sample.brightness(),
                });
                prop_assert_eq!(actual.motion, sample.motion());
                prop_assert_eq!(actual.pads, flags.footpad);
                prop_assert_eq!(actual.fault, NonZeroU8::new(sample.fault()));
                prop_assert_eq!(actual.erpm, i32::from(sample.erpm()));
                prop_assert_eq!(
                    actual.input_current,
                    CentiampCurrent::from_centiamps(i32::from(sample.input_amps()) * 100)
                );
                prop_assert_eq!(actual.decivolts, sample.voltage());
            }
            (expected, actual) => {
                let actual = match actual {
                    None => "None",
                    Some(Reply::Disabled) => "Some(Disabled)",
                    Some(Reply::Sample { .. }) => "Some(Sample)",
                };
                prop_assert!(false, "refloat decode mismatch: expected={expected:?}, got={actual}");
            }
        }
    }

    #[test]
    fn link_state_machine_matches_reference_model(
        ops in prop::collection::vec(arb_link_op(), 0..80),
    ) {
        let mut link = Link::default();
        let mut stream = Link::streaming();
        let mut stream_out = None;
        let mut pending: Option<PendingSource> = None;
        let mut phase = PHASE_REFLOAT_UNIDENTIFIED;
        let mut last_pct: Option<Percent> = None;
        let mut slot_out: Option<Telemetry> = None;

        let account_miss = |pending: Option<PendingSource>, phase: &mut u8| {
            if pending == Some(PendingSource::Refloat) {
                *phase = if *phase == PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS
                    || *phase >= PHASE_REFLOAT_IDENTIFIED_MAX_MISS
                {
                    PHASE_VESC_FALLBACK_FULL
                } else {
                    *phase + 1
                };
            }
        };

        for op in ops {
            match op {
                LinkOp::RequestUniversal => {
                    account_miss(pending, &mut phase);
                    let expect_selective = phase >= PHASE_VESC_FALLBACK_MIN;
                    if phase >= PHASE_VESC_FALLBACK_MIN {
                        phase = if phase > PHASE_VESC_FALLBACK_MIN {
                            phase - 1
                        } else {
                            PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS
                        };
                        pending = Some(PendingSource::Vesc);
                    } else {
                        pending = Some(PendingSource::Refloat);
                    }

                    let req = link.request_universal();
                    prop_assert_eq!(stream.request_universal_kind().frame(), req);
                    if expect_selective {
                        prop_assert_eq!(req, &VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
                    } else {
                        prop_assert_ne!(req, &VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
                    }
                }
                LinkOp::ExpectSettings => {
                    pending = Some(PendingSource::Vesc);
                    link.expect_settings_telemetry();
                    stream.expect_settings_telemetry();
                }
                LinkOp::DeferReprobe => {
                    if phase == PHASE_VESC_FALLBACK_MIN {
                        phase = PHASE_VESC_FALLBACK_MIN + 1;
                    }
                    link.defer_refloat_reprobe();
                    stream.defer_refloat_reprobe();
                }
                LinkOp::ReceiveRefloatSample => {
                    let body = valid_refloat_body();
                    let prev_out = slot_out;
                    let st = link.receive_body_into(&body, &mut slot_out);
                    let (stream_status, battery) = stream.receive_sample(&body, &mut stream_out);
                    prop_assert_eq!(stream_status, st);
                    prop_assert_eq!(battery, if st == ReceiveStatus::Sample { link.last_vesc_battery_pct() } else { None });
                    if pending == Some(PendingSource::Refloat) {
                        pending = None;
                        phase = PHASE_REFLOAT_IDENTIFIED;
                        last_pct = None;
                        prop_assert_eq!(st, ReceiveStatus::Sample);
                        prop_assert!(slot_out.is_some());
                    } else {
                        prop_assert_eq!(st, ReceiveStatus::Error);
                        prop_assert_eq!(slot_out, prev_out);
                    }
                }
                LinkOp::ReceiveDisabled => {
                    let body = [COMM_CUSTOM_APP_DATA, 101, 24];
                    let prev_out = slot_out;
                    let st = link.receive_body_into(&body, &mut slot_out);
                    let (stream_status, battery) = stream.receive_sample(&body, &mut stream_out);
                    prop_assert_eq!(stream_status, st);
                    prop_assert_eq!(battery, if st == ReceiveStatus::Sample { link.last_vesc_battery_pct() } else { None });
                    if pending == Some(PendingSource::Refloat) {
                        pending = None;
                        phase = PHASE_VESC_FALLBACK_FULL;
                        last_pct = None;
                        prop_assert_eq!(st, ReceiveStatus::Disabled);
                        prop_assert_eq!(slot_out, None);
                    } else {
                        prop_assert_eq!(st, ReceiveStatus::Error);
                        prop_assert_eq!(slot_out, prev_out);
                    }
                }
                LinkOp::ReceiveSelective(batt) => {
                    let body = build_selective(
                        SelectiveFields {
                            mask: VALUES_SETUP_SELECTIVE_MASK,
                            curr_in: 0,
                            duty: 0,
                            erpm: 0,
                            dv: 600,
                            batt,
                            fault: 0,
                        },
                        &[],
                    );
                    let prev_out = slot_out;
                    let st = link.receive_body_into(&body, &mut slot_out);
                    let (stream_status, battery) = stream.receive_sample(&body, &mut stream_out);
                    prop_assert_eq!(stream_status, st);
                    prop_assert_eq!(battery, if st == ReceiveStatus::Sample { link.last_vesc_battery_pct() } else { None });
                    if pending == Some(PendingSource::Vesc) {
                        pending = None;
                        last_pct = (batt <= 1000)
                            .then(|| Percent::try_new((batt / 10) as u8).expect("valid pct"));
                        prop_assert_eq!(st, ReceiveStatus::Sample);
                        prop_assert!(slot_out.is_some());
                    } else {
                        prop_assert_eq!(st, ReceiveStatus::Error);
                        prop_assert_eq!(slot_out, prev_out);
                    }
                }
                LinkOp::ReceiveCorrupt => {
                    let body = [COMM_CUSTOM_APP_DATA, 99, 0];
                    let prev_out = slot_out;
                    prop_assert_eq!(link.receive_body_into(&body, &mut slot_out), ReceiveStatus::Error);
                    prop_assert_eq!(stream.receive_sample(&body, &mut stream_out), (ReceiveStatus::Error, None));
                    prop_assert_eq!(slot_out, prev_out);
                }
            }

            prop_assert_eq!(stream_out, slot_out);
            prop_assert_eq!(stream.in_vesc_fallback(), link.in_vesc_fallback());
            prop_assert_eq!(link.in_vesc_fallback(), phase >= PHASE_VESC_FALLBACK_MIN);
            prop_assert_eq!(link.last_vesc_battery_pct(), last_pct);
        }
    }
}
