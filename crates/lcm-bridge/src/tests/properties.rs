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
        (0_u8..108, any::<u8>()).prop_map(|(page, fill)| {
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
        let mut tx = [0xa5_u8; MAX_TX_CHUNK];
        let len = encode_selective_values_reply_from(
            SelectiveValuesSample {
                input_current_amps,
                duty_ratio,
                erpm,
                input_volts,
                battery_fraction,
                fault_active,
                fault_wire_code,
            },
            &mut tx,
        )
        .expect("finite core telemetry must encode");

        prop_assert_eq!(len, SELECTIVE_VALUES_REPLY_FRAME_LEN);
        let body = vesc_protocol::parse_short_frame(&tx[..len])
            .expect("encoded reply must be valid short frame");
        prop_assert_eq!(body.len(), 20);
        prop_assert_eq!(body[0], vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE);
        prop_assert_eq!(&body[1..5], &SELECTIVE_VALUES_MASK.to_be_bytes());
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
        let expected_fault = if fault_active && fault_wire_code == 0 {
            1
        } else {
            fault_wire_code
        };
        prop_assert_eq!(body[19], expected_fault);
    }

    #[test]
    fn selective_values_reply_rejects_any_non_finite_core_field(
        field in 0_u8..4,
        bad in non_finite_f32(),
    ) {
        let mut sample = SelectiveValuesSample {
            input_current_amps: 1.0,
            duty_ratio: 0.2,
            erpm: 100.0,
            input_volts: 60.0,
            battery_fraction: 0.5,
            fault_active: false,
            fault_wire_code: 0,
        };
        match field {
            0 => sample.input_current_amps = bad,
            1 => sample.duty_ratio = bad,
            2 => sample.erpm = bad,
            _ => sample.input_volts = bad,
        }
        let mut tx = [0xa5_u8; MAX_TX_CHUNK];
        prop_assert_eq!(encode_selective_values_reply_from(sample, &mut tx), None);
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
        let before_settings = state.settings_snapshot();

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
        prop_assert_eq!(state.settings_snapshot(), before_settings);
    }

    #[test]
    fn ui_status_replies_never_leak_stale_scratch_bytes(
        cmd in prop_oneof![
            Just(CMD_STATUS),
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
            let is_raw = matches!(action, TxAction::Raw { .. });
            prop_assert!(is_raw, "expected ENTER_OTA Raw action, got {action:?}");
        } else if settings_queued {
            let is_settings = matches!(action, TxAction::SettingsRequest { .. });
            prop_assert!(is_settings, "expected SettingsRequest action, got {action:?}");
        } else {
            prop_assert_eq!(action, TxAction::ReplySelectiveValues);
        }
    }
}
