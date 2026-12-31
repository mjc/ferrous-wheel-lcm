use super::*;
use proptest::prelude::*;
use std::vec;

fn non_finite_f32() -> impl Strategy<Value = f32> {
    prop_oneof![Just(f32::NAN), Just(f32::INFINITY), Just(f32::NEG_INFINITY)]
}

fn bounded_finite_f32() -> impl Strategy<Value = f32> {
    prop_oneof![
        Just(0.0_f32),
        Just(-0.0_f32),
        -200.0_f32..=200.0_f32,
        -100_000.0_f32..=100_000.0_f32,
        Just(1.0_f32),
        Just(-1.0_f32),
    ]
}

fn battery_fraction_strategy() -> impl Strategy<Value = f32> {
    prop_oneof![
        0.0_f32..=1.0_f32,
        -2.0_f32..-0.001_f32,
        1.001_f32..=2.0_f32,
        non_finite_f32(),
    ]
}

fn valid_bridge_commands() -> impl Strategy<Value = (std::vec::Vec<u8>, usize)> {
    prop_oneof![
        Just((std::vec![CMD_STATUS], 15)),
        Just((std::vec![CMD_HELLO], 18)),
        Just((std::vec![CMD_HELLO, 1], 18)),
        Just((std::vec![CMD_UPDATE_BEGIN], 2)),
        Just((std::vec![CMD_UPDATE_STATUS], 12)),
        Just((std::vec![CMD_UPDATE_ENTER_OTA], 2)),
        Just((std::vec![CMD_UPDATE_RESET], 2)),
        Just((std::vec![CMD_UPDATE_EMBEDDED], 6)),
        Just((std::vec![CMD_UPDATE_EMBEDDED, 1], 2)),
        Just((std::vec![CMD_SETTINGS_GET], 3)),
        Just((std::vec![CMD_SETTINGS_SET, 1, 2], 3)),
        Just((std::vec![CMD_SETTINGS_POLL], 14)),
        Just((std::vec![CMD_SETTINGS_CANCEL], 2)),
        (0_u8..lcm_protocol::update::APP_PAGES_U8, any::<u8>()).prop_map(|(page, fill)| {
            let mut pkt = std::vec![CMD_UPDATE_PAGE, page];
            pkt.resize(2 + PAGE_SIZE, fill);
            (pkt, 2)
        }),
        any::<u16>().prop_map(|crc| {
            let [hi, lo] = crc.to_be_bytes();
            (std::vec![CMD_UPDATE_ARM, hi, lo], 2)
        }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn selective_values_reply_roundtrips_finite_samples(
        input_current_amps in bounded_finite_f32(),
        duty_ratio in -1.5_f32..=1.5_f32,
        erpm in bounded_finite_f32(),
        input_volts in bounded_finite_f32(),
        battery_fraction in battery_fraction_strategy(),
        fault_active in any::<bool>(),
        fault_wire_code in any::<u8>(),
    ) {
        use vesc_protocol::telemetry::{
            SelectiveValuesLcm, VALUES_SETUP_LCM_FRAME_LEN, VALUES_SETUP_LCM_MASK,
            VALUES_SETUP_LCM_PAYLOAD_LEN, normalize_fault_code,
        };

        let reply = SelectiveValuesLcm::try_from_telemetry_f32(
            input_current_amps,
            duty_ratio,
            erpm,
            input_volts,
            battery_fraction,
            fault_active,
            fault_wire_code,
        )
        .expect("finite core telemetry must encode");

        let frame = reply.encode_frame();
        prop_assert_eq!(frame.len(), VALUES_SETUP_LCM_FRAME_LEN);
        let body = vesc_protocol::parse_short_frame(&frame)
            .expect("encoded reply must be valid short frame");
        prop_assert_eq!(body.len(), VALUES_SETUP_LCM_PAYLOAD_LEN);
        prop_assert_eq!(body[0], vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE);
        prop_assert_eq!(&body[1..5], &VALUES_SETUP_LCM_MASK.to_be_bytes());
        prop_assert_eq!(
            i32::from_be_bytes(body[5..9].try_into().unwrap()),
            vesc_protocol::buffer::saturating_round_f32_to_i32(input_current_amps * 100.0_f32)
        );
        prop_assert_eq!(
            i16::from_be_bytes(body[9..11].try_into().unwrap()),
            vesc_protocol::buffer::saturating_round_f32_to_i16(duty_ratio * 1000.0_f32)
        );
        prop_assert_eq!(
            i32::from_be_bytes(body[11..15].try_into().unwrap()),
            vesc_protocol::buffer::saturating_round_f32_to_i32(erpm)
        );
        prop_assert_eq!(
            u16::from_be_bytes(body[15..17].try_into().unwrap()),
            vesc_protocol::buffer::saturating_round_f32_to_u16(input_volts * 10.0_f32)
        );
        let expected_batt = if battery_fraction.is_finite()
            && (0.0_f32..=1.0_f32).contains(&battery_fraction)
        {
            vesc_protocol::buffer::saturating_round_f32_to_u16(battery_fraction * 1000.0_f32)
        } else {
            u16::MAX
        };
        prop_assert_eq!(
            u16::from_be_bytes(body[17..19].try_into().unwrap()),
            expected_batt
        );
        prop_assert_eq!(body[19], normalize_fault_code(fault_active, fault_wire_code));
    }

    #[test]
    fn selective_values_reply_rejects_any_non_finite_core_field(
        field in 0_u8..4,
        bad in non_finite_f32(),
    ) {
        use vesc_protocol::telemetry::SelectiveValuesLcm;

        let (mut curr, mut duty, mut erpm, mut volts) = (1.0_f32, 0.2_f32, 100.0_f32, 60.0_f32);
        match field {
            0 => curr = bad,
            1 => duty = bad,
            2 => erpm = bad,
            _ => volts = bad,
        }
        prop_assert_eq!(
            SelectiveValuesLcm::try_from_telemetry_f32(curr, duty, erpm, volts, 0.5, false, 0),
            None
        );
    }

    #[test]
    fn footpad_state_from_adc_fails_closed_on_invalid_readings(
        left in prop_oneof![
            Just(None),
            non_finite_f32().prop_map(Some),
            (-10.0_f32..-0.001_f32).prop_map(Some),
            (0.0_f32..=5.0_f32).prop_map(Some),
        ],
        right in prop_oneof![
            Just(None),
            non_finite_f32().prop_map(Some),
            (-10.0_f32..-0.001_f32).prop_map(Some),
            (0.0_f32..=5.0_f32).prop_map(Some),
        ],
    ) {
        use refloat_protocol::FootpadState;

        let actual = FootpadState::from_adc(left, right, FOOTPAD_ACTIVE_VOLTS);
        let expected = match (left, right) {
            (Some(l), Some(r)) if l.is_finite() && r.is_finite() && l >= 0.0 && r >= 0.0 => {
                match (l >= FOOTPAD_ACTIVE_VOLTS, r >= FOOTPAD_ACTIVE_VOLTS) {
                    (false, false) => FootpadState::None,
                    (true, false) => FootpadState::Left,
                    (false, true) => FootpadState::Right,
                    (true, true) => FootpadState::Both,
                }
            }
            _ => FootpadState::Both,
        };
        prop_assert_eq!(actual, expected);
    }

    #[test]
    fn lcm_motor_sample_classifies_stationary_vs_startup_and_normalizes_fault(
        input_current_amps in -5.0_f32..=5.0_f32,
        duty_ratio in -0.5_f32..=0.5_f32,
        erpm in -50.0_f32..=50.0_f32,
        input_volts in 20.0_f32..=100.0_f32,
        fault_active in any::<bool>(),
        fault_wire_code in any::<u8>(),
    ) {
        use refloat_protocol::{
            FootpadState, LcmMotorSample, LcmStationaryThresholds, RefloatState,
        };

        let sample = LcmMotorSample {
            input_current_amps,
            duty_ratio,
            erpm,
            input_volts,
            fault_active,
            fault_wire_code,
        };
        let thresholds = LcmStationaryThresholds::DEFAULT;
        let expected_fault =
            vesc_protocol::telemetry::normalize_fault_code(fault_active, fault_wire_code);
        let expected_stationary = expected_fault == 0
            && (-thresholds.max_erpm..=thresholds.max_erpm).contains(&erpm)
            && (-thresholds.max_current_amps..=thresholds.max_current_amps)
                .contains(&input_current_amps)
            && (-thresholds.max_duty_ratio..=thresholds.max_duty_ratio).contains(&duty_ratio);

        prop_assert_eq!(sample.normalized_fault(), expected_fault);
        prop_assert_eq!(sample.is_stationary(thresholds), expected_stationary);

        let built = sample
            .try_to_sample(FootpadState::None, thresholds)
            .expect("bounded valid voltage encodes");
        let expected_state = if expected_stationary {
            RefloatState::FaultStartup
        } else {
            RefloatState::Startup
        };
        prop_assert_eq!(built.flags().state, expected_state);
        prop_assert_eq!(built.fault(), expected_fault);
    }

    #[test]
    fn short_reply_buffer_never_mutates_state_for_any_command(
        (cmd, min_len) in valid_bridge_commands(),
        short_offset in 1_usize..=15,
        uart_ready in any::<bool>(),
    ) {
        let buf_len = min_len.saturating_sub(short_offset);
        let mut state = BridgeState::new();
        if uart_ready {
            state.set_uart_status(UartStatus::Ready);
        }
        let before_status = state.status_snapshot();
        let before_uart = before_status.uart_status;
        let before_rx_bytes = before_status.rx_bytes;
        let before_tx_bytes = before_status.tx_bytes;
        let before_rx_frames = before_status.rx_frames;
        let before_frame = before_status.last_frame.to_vec();
        let before_update = state.update_snapshot();
        let settings = |state: &BridgeState| {
            let s = state.settings_snapshot();
            (s.phase, s.seq, s.op, s.has_snapshot, s.status, *s.snapshot)
        };
        let before_settings = settings(&state);

        let mut tiny = std::vec![0xa5_u8; buf_len];
        prop_assert_eq!(handle_command(&mut state, &cmd, &mut tiny), None);
        prop_assert!(tiny.iter().all(|&b| b == 0xa5));

        let after_status = state.status_snapshot();
        prop_assert_eq!(after_status.uart_status, before_uart);
        prop_assert_eq!(after_status.rx_bytes, before_rx_bytes);
        prop_assert_eq!(after_status.tx_bytes, before_tx_bytes);
        prop_assert_eq!(after_status.rx_frames, before_rx_frames);
        prop_assert_eq!(after_status.last_frame, before_frame.as_slice());
        prop_assert_eq!(state.update_snapshot(), before_update);
        prop_assert_eq!(settings(&state), before_settings);
    }

    #[test]
    fn ui_status_replies_never_leak_stale_scratch_bytes(
        cmd in prop_oneof![
            Just(CMD_STATUS),
            Just(CMD_HELLO),
            Just(CMD_UPDATE_STATUS),
            Just(CMD_SETTINGS_POLL),
            Just(CMD_UPDATE_EMBEDDED),
        ],
        uart_ready in any::<bool>(),
        seed_rx in proptest::collection::vec(any::<u8>(), 0..32),
    ) {
        let mut state_a = BridgeState::new();
        let mut state_b = BridgeState::new();
        let mut tx = [0_u8; MAX_TX_CHUNK];
        for s in [&mut state_a, &mut state_b] {
            if uart_ready {
                s.set_uart_status(UartStatus::Ready);
            }
            for &b in &seed_rx {
                let _ = s.push_rx_byte(b, &mut tx);
            }
        }
        let mut scratch_a = [0xa5_u8; MAX_REPLY_LEN];
        let mut scratch_b = [0x5a_u8; MAX_REPLY_LEN];
        let len_a = handle_command(&mut state_a, &[cmd], &mut scratch_a).unwrap();
        let len_b = handle_command(&mut state_b, &[cmd], &mut scratch_b).unwrap();
        prop_assert_eq!(len_a, len_b);
        prop_assert_eq!(&scratch_a[..len_a], &scratch_b[..len_b]);
        prop_assert!(scratch_a[len_a..].iter().all(|&b| b == 0xa5));
        prop_assert!(scratch_b[len_b..].iter().all(|&b| b == 0x5a));
    }

    #[test]
    fn selective_poll_respects_enter_ota_settings_telemetry_priority(
        arm_ota in any::<bool>(),
        queue_enter_ota in any::<bool>(),
        queue_settings in any::<bool>(),
    ) {
        let mut state = BridgeState::new();
        state.set_uart_status(UartStatus::Ready);
        let mut reply = [0_u8; MAX_REPLY_LEN];
        if arm_ota {
            arm_update_via_commands(&mut state, &support::valid_image(9, 0x5a));
            if queue_enter_ota {
                prop_assert_eq!(
                    handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
                    Some(2)
                );
                prop_assert_eq!(reply[1], 0);
            }
        }
        let settings_queued = if queue_settings {
            let _ = handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply);
            reply[1] == 0
        } else {
            false
        };
        prop_assert_eq!(settings_queued, queue_settings && !arm_ota);

        let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
        let mut tx = [0_u8; MAX_TX_CHUNK];
        let mut offset = 0;
        let action = state.process_rx_until_action(&poll, &mut offset, &mut tx);
        if arm_ota && queue_enter_ota {
            prop_assert_eq!(action, TxAction::EnterOta);
        } else if settings_queued {
            let is_settings = matches!(action, TxAction::SettingsRequest { .. });
            prop_assert!(is_settings, "expected SettingsRequest action, got {action:?}");
        } else {
            prop_assert_eq!(action, TxAction::ReplySelectiveValues);
        }
    }
}
