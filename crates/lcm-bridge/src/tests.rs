use super::*;

#[test]
fn hello_reports_liveness_age_frame_kind_and_auto_queues_settings() {
    let mut state = BridgeState::new();
    state.set_uart_status(UartStatus::Ready);
    let mut reply = [0_u8; MAX_REPLY_LEN];

    // Fresh bridge has no frames and must not auto-queue settings.
    let len = handle_command(&mut state, &[CMD_HELLO, 1], &mut reply).unwrap();
    assert_eq!(len, 18);
    assert_eq!(reply[0], CMD_HELLO);
    assert_eq!(reply[1], UartStatus::Ready.id());
    assert_eq!(u32::from_le_bytes(reply[2..6].try_into().unwrap()), 0);
    assert_eq!(
        u16::from_le_bytes(reply[6..8].try_into().unwrap()),
        u16::MAX
    );
    assert_eq!(reply[8], FrameKind::None.id());
    assert_eq!(reply[15], 0xff);
    assert!(!state.is_settings_in_flight());

    // Short reply buffer must not auto-queue settings.
    let mut tiny = [0xa5_u8; 17];
    assert_eq!(handle_command(&mut state, &[CMD_HELLO, 1], &mut tiny), None);
    assert!(tiny.iter().all(|&b| b == 0xa5));
    assert!(!state.is_settings_in_flight());

    // Receiving a valid app poll resets rx_age_ms to 0 and marks FrameKind::App.
    let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    let _ = state.process_rx_until_action(&poll, &mut offset, &mut tx);
    state.advance_rx_age_ms(40);
    assert!(state.is_app_live());

    // Read-only [0x02] reports live state without queueing settings.
    let len = handle_command(&mut state, &[CMD_HELLO], &mut reply).unwrap();
    assert_eq!(len, 18);
    assert_eq!(u32::from_le_bytes(reply[2..6].try_into().unwrap()), 1);
    assert_eq!(u16::from_le_bytes(reply[6..8].try_into().unwrap()), 40);
    assert_eq!(reply[8], FrameKind::App.id());
    assert_eq!(reply[15], 0xff);
    assert!(!state.is_settings_in_flight());

    // [0x02, 0x01] queues a fresh settings GET in the same round-trip.
    let len = handle_command(&mut state, &[CMD_HELLO, 1], &mut reply).unwrap();
    assert_eq!(len, 18);
    assert_eq!(reply[15], 0);
    assert_eq!(reply[16], 1);
    assert_eq!(reply[17], 1);
    assert!(state.is_settings_in_flight());

    // Second [0x02, 0x01] reports busy request (2) with the active seq.
    let len = handle_command(&mut state, &[CMD_HELLO, 1], &mut reply).unwrap();
    assert_eq!(len, 18);
    assert_eq!(reply[15], 2);
    assert_eq!(reply[16], 1);

    // Cancel and let rx_age_ms reach LIVE_FRAME_MAX_AGE_MS: stale frame must not auto-queue.
    handle_command(&mut state, &[CMD_SETTINGS_CANCEL], &mut reply).unwrap();
    state.advance_rx_age_ms(LIVE_FRAME_MAX_AGE_MS - 40);
    assert!(!state.is_app_live());
    let len = handle_command(&mut state, &[CMD_HELLO, 1], &mut reply).unwrap();
    assert_eq!(len, 18);
    assert_eq!(
        u16::from_le_bytes(reply[6..8].try_into().unwrap()),
        LIVE_FRAME_MAX_AGE_MS
    );
    assert_eq!(reply[15], 0xff);
    assert!(!state.is_settings_in_flight());

    // Unrecognized valid short frame classifies as FrameKind::None (fail-closed).
    let unknown_payload = [99_u8, 1, 2];
    let crc = lcm_protocol::crc(&unknown_payload).to_be_bytes();
    let unknown = [0x02, 3, 99, 1, 2, crc[0], crc[1], 0x03];
    offset = 0;
    let _ = state.process_rx_until_action(&unknown, &mut offset, &mut tx);
    let len = handle_command(&mut state, &[CMD_HELLO, 1], &mut reply).unwrap();
    assert_eq!(len, 18);
    assert_eq!(u16::from_le_bytes(reply[6..8].try_into().unwrap()), 0);
    assert_eq!(reply[8], FrameKind::None.id());
    assert_eq!(reply[15], 0xff);

    // Bootloader frame classifies as FrameKind::Loader and does not auto-queue settings.
    let mut req = [0_u8; update::REQUEST_LEN];
    req[2..7].copy_from_slice(&update::FRAME_PREFIX);
    req[8] = 0;
    req[9..13].copy_from_slice(&1_u32.to_le_bytes());
    assert!(seal_short_frame(&mut req));
    offset = 0;
    let _ = state.process_rx_until_action(&req, &mut offset, &mut tx);
    let len = handle_command(&mut state, &[CMD_HELLO, 1], &mut reply).unwrap();
    assert_eq!(len, 18);
    assert_eq!(reply[8], FrameKind::Loader.id());
    assert_eq!(reply[15], 0xff);

    // Armed OTA blocks auto-queue with SETTINGS_ACK_BUSY_OTA (1).
    arm_update_via_commands(&mut state, &support::valid_image(9, 0x5a));
    offset = 0;
    let _ = state.process_rx_until_action(&poll, &mut offset, &mut tx);
    let len = handle_command(&mut state, &[CMD_HELLO, 1], &mut reply).unwrap();
    assert_eq!(len, 18);
    assert_eq!(reply[8], FrameKind::App.id());
    assert_eq!(reply[14], OtaState::Armed.id());
    assert_eq!(reply[15], 1);
    assert!(!state.is_settings_in_flight());
}

#[test]
fn bridge_state_fits_the_vesc_lisp_memory_pool_budget() {
    let size = core::mem::size_of::<BridgeState>();
    std::println!("BridgeState size: {size} bytes");
    assert!(size <= 20_480);
}

fn arm_update_via_commands(
    state: &mut BridgeState,
    image: &[u8; lcm_protocol::update::APP_SLOT_SIZE],
) {
    let mut reply = [0_u8; MAX_REPLY_LEN];
    assert_eq!(
        handle_command(state, &[CMD_UPDATE_BEGIN], &mut reply),
        Some(2)
    );
    assert_eq!(&reply[..2], &[CMD_UPDATE_BEGIN, 0]);
    for page in 0..lcm_protocol::update::APP_PAGES_U8 {
        let mut packet = std::vec![CMD_UPDATE_PAGE, page];
        packet.extend_from_slice(&image[usize::from(page) * 128..(usize::from(page) + 1) * 128]);
        assert_eq!(handle_command(state, &packet, &mut reply), Some(2));
        assert_eq!(&reply[..2], &[CMD_UPDATE_PAGE, page]);
    }
    let mut arm = [CMD_UPDATE_ARM, 0, 0];
    arm[1..3].copy_from_slice(&lcm_protocol::crc(image).to_be_bytes());
    assert_eq!(handle_command(state, &arm, &mut reply), Some(2));
    assert_eq!(&reply[..2], &[CMD_UPDATE_ARM, 0]);
}

#[test]
fn update_commands_upload_arm_status_enter_and_reset() {
    let mut state = BridgeState::new();
    let mut reply = [0_u8; MAX_REPLY_LEN];
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
        Some(2)
    );
    assert_eq!(&reply[..2], &[CMD_UPDATE_ENTER_OTA, 1]);

    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
        Some(2)
    );
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_PAGE, 0], &mut reply),
        Some(2)
    );
    assert_eq!(&reply[..2], &[CMD_UPDATE_PAGE, 0xfe]);
    let mut invalid_page = [0_u8; 130];
    invalid_page[0] = CMD_UPDATE_PAGE;
    invalid_page[1] = lcm_protocol::update::APP_PAGES_U8;
    assert_eq!(
        handle_command(&mut state, &invalid_page, &mut reply),
        Some(2)
    );
    assert_eq!(&reply[..2], &[CMD_UPDATE_PAGE, 0xff]);

    let image = support::valid_image(9, 0x5a);
    arm_update_via_commands(&mut state, &image);
    // An armed session rejects a second upload until explicitly cleared.
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
        Some(2)
    );
    assert_eq!(&reply[..2], &[CMD_UPDATE_BEGIN, 1]);
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_STATUS], &mut reply),
        Some(12)
    );
    assert_eq!(&reply[..4], &[CMD_UPDATE_STATUS, 2, 0, 0xff]);
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_RESET], &mut reply),
        Some(2)
    );
    assert_eq!(&reply[..2], &[CMD_UPDATE_RESET, 0]);
    assert_eq!(state.update_snapshot().state, OtaState::Idle);

    // Querying embedded firmware info always returns a 6-byte frame;
    // arming reports either 0 (when built with embed-app) or 2 (no bundled image).
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_EMBEDDED], &mut reply),
        Some(6)
    );
    assert_eq!(reply[0], CMD_UPDATE_EMBEDDED);
    let has_embedded = reply[1];
    assert!(has_embedded <= 1);
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_EMBEDDED, 1], &mut reply),
        Some(2)
    );
    assert_eq!(
        &reply[..2],
        &[CMD_UPDATE_EMBEDDED, if has_embedded == 1 { 0 } else { 2 }]
    );
    if has_embedded == 1 {
        assert_eq!(state.update_snapshot().state, OtaState::Armed);
        // Second arm while active reports busy (1).
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_EMBEDDED, 1], &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_EMBEDDED, 1]);
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_RESET], &mut reply),
            Some(2)
        );
    }
}

#[test]
fn update_enter_ota_is_session_bound_and_cancelled_by_update_traffic() {
    let mut state = BridgeState::new();
    let mut reply = [0_u8; MAX_REPLY_LEN];
    arm_update_via_commands(&mut state, &support::valid_image(9, 0x5a));

    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
        Some(2)
    );
    assert_eq!(&reply[..2], &[CMD_UPDATE_ENTER_OTA, 0]);
    let poll = vesc_protocol::telemetry::VALUES_REQUEST_FRAME;
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    let action = state.process_rx_until_action(&poll, &mut offset, &mut tx);
    assert_eq!(action, TxAction::EnterOta);
    assert_eq!(tx, [0; MAX_TX_CHUNK], "static command does not use scratch");

    // Re-queue ENTER_OTA, then observe a bootloader request: queued reboot must be cleared
    // so a subsequent app poll never gets a stale ENTER_OTA_FRAME.
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
        Some(2)
    );
    let mut req = [0_u8; update::REQUEST_LEN];
    req[2..7].copy_from_slice(&update::FRAME_PREFIX);
    req[8] = update::MANIFEST_PAGE_INDEX;
    req[9..13].copy_from_slice(&1_u32.to_le_bytes());
    assert!(seal_short_frame(&mut req));
    offset = 0;
    assert!(matches!(
        state.process_rx_until_action(&req, &mut offset, &mut tx,),
        TxAction::SendPage { .. }
    ));
    offset = 0;
    assert!(matches!(
        state.process_rx_until_action(&poll, &mut offset, &mut tx,),
        TxAction::None
    ));
}
use lcm_protocol::PAGE_SIZE;
use vesc_protocol::seal_short_frame;
use vescpkg_rs::testing::FirmwareTest;

#[test]
fn captures_valid_short_vesc_frame_and_reports_status() {
    let mut state = BridgeState::new();
    state.set_uart_status(UartStatus::Ready);
    let mut ota_reply = [0_u8; MAX_TX_CHUNK];
    let mut frame = [0_u8; 8];
    let frame_len = refloat_protocol::encode_lcm_poll_reply_frame_into(
        &refloat_protocol::LcmPollReply::Disabled,
        &mut frame,
    )
    .unwrap();
    assert_eq!(frame_len, frame.len());
    assert!(!state.push_rx_byte(0xff, &mut ota_reply));
    for b in frame {
        assert!(!state.push_rx_byte(b, &mut ota_reply));
    }

    let mut reply = [0_u8; MAX_REPLY_LEN];
    let len = handle_command(&mut state, &[CMD_STATUS], &mut reply).unwrap();
    assert_eq!(len, 15 + frame.len());
    assert_eq!(reply[0], CMD_STATUS);
    assert_eq!(reply[1], UartStatus::Ready as u8);
    assert_eq!(u32::from_le_bytes(reply[2..6].try_into().unwrap()), 9);
    assert_eq!(u32::from_le_bytes(reply[10..14].try_into().unwrap()), 1);
    assert_eq!(&reply[15..len], &frame);
}

#[test]
fn runs_in_firmware_test_and_dispatches_update_commands() {
    let fw = FirmwareTest::new();
    let pkg = fw.start_package::<LcmBridgePackage>().unwrap();

    let status = pkg.dispatch_app_data(&[CMD_STATUS]).unwrap();
    assert_eq!(status.as_bytes().map(<[u8]>::len), Some(15));

    let reset = pkg.dispatch_app_data(&[CMD_UPDATE_RESET]).unwrap();
    assert_eq!(reset.as_bytes(), Some(&[CMD_UPDATE_RESET, 0][..]));
    assert_eq!(pkg.stop(), vescpkg_rs::PackageStopDisposition::Drop);
}

#[test]
fn golden_vector_for_status_with_stale_scratch() {
    let mut state = BridgeState::new();
    state.set_uart_status(UartStatus::Ready);
    let mut ota_reply = [0_u8; MAX_TX_CHUNK];
    let payload = [36_u8, 101, 24];
    let frame_crc = lcm_protocol::crc(&payload).to_be_bytes();
    let frame = [
        0x02,
        3,
        payload[0],
        payload[1],
        payload[2],
        frame_crc[0],
        frame_crc[1],
        0x03,
    ];
    for b in frame {
        assert!(!state.push_rx_byte(b, &mut ota_reply));
    }
    state.record_tx_bytes(0x12);

    // Helper always pre-fills scratch with 0xa5 to catch uninitialized bytes.
    let run = |s: &mut BridgeState, cmd: &[u8]| -> std::vec::Vec<u8> {
        let mut scratch = [0xa5_u8; MAX_REPLY_LEN];
        let len = handle_command(s, cmd, &mut scratch).expect("expected reply");
        scratch[..len].to_vec()
    };

    // 0x01 STATUS
    assert_eq!(
        run(&mut state, &[CMD_STATUS]),
        [
            CMD_STATUS,
            UartStatus::Ready.id(),
            8,
            0,
            0,
            0,
            0x12,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            8,
            frame[0],
            frame[1],
            frame[2],
            frame[3],
            frame[4],
            frame[5],
            frame[6],
            frame[7],
        ]
    );
}

#[test]
fn short_reply_buffer_preflights_without_mutating_state() {
    let mut state = BridgeState::new();
    let mut reply = [0_u8; MAX_REPLY_LEN];
    let mut tiny1 = [0xa5_u8; 1];

    // OTA_BEGIN must not transition from Idle to Loading.
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut tiny1),
        None
    );
    assert_eq!(state.update_snapshot().state, OtaState::Idle);

    // OTA_STATUS requires 12 bytes.
    let mut tiny11 = [0xa5_u8; 11];
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_STATUS], &mut tiny11),
        None
    );

    // Start loading validly, fill all 112 pages, then verify OTA_PAGE & OTA_ARM preflight.
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
        Some(2)
    );
    let img = support::valid_image(1, 0x5a);
    for page in 0..usize::from(update::APP_PAGES_U8) {
        let mut pkt = [0_u8; 2 + PAGE_SIZE];
        pkt[0] = CMD_UPDATE_PAGE;
        pkt[1] = u8::try_from(page).unwrap();
        pkt[2..].copy_from_slice(&img[page * PAGE_SIZE..(page + 1) * PAGE_SIZE]);
        if page == 0 {
            // Undersized reply rejects without accepting page 0.
            assert_eq!(handle_command(&mut state, &pkt, &mut tiny1), None);
            continue;
        }
        assert_eq!(handle_command(&mut state, &pkt, &mut reply), Some(2));
    }
    let mut arm = [0u8; 3];
    arm[0] = CMD_UPDATE_ARM;
    arm[1..].copy_from_slice(&lcm_protocol::crc(&img).to_be_bytes());
    // Page 0 was never accepted because its reply buffer was too small.
    assert_eq!(handle_command(&mut state, &arm, &mut reply), Some(2));
    assert_eq!(&reply[..2], &[CMD_UPDATE_ARM, 2]);

    // Now upload page 0 and verify OTA_ARM with 1-byte buffer does not arm.
    let mut pkt0 = [0_u8; 2 + PAGE_SIZE];
    pkt0[0] = CMD_UPDATE_PAGE;
    pkt0[1] = 0;
    pkt0[2..].copy_from_slice(&img[..PAGE_SIZE]);
    assert_eq!(handle_command(&mut state, &pkt0, &mut reply), Some(2));
    assert_eq!(handle_command(&mut state, &arm, &mut tiny1), None);
    assert_eq!(state.update_snapshot().state, OtaState::Loading);
}

#[test]
fn firmware_test_preserves_none_reply_after_valid_reply() {
    let fw = FirmwareTest::new();
    let pkg = fw.start_package::<LcmBridgePackage>().unwrap();

    let status = pkg.dispatch_app_data(&[CMD_STATUS]).unwrap();
    assert_eq!(status.as_bytes().map(<[u8]>::len), Some(15));

    let unknown = pkg.dispatch_app_data(&[0x99]).unwrap();
    assert_eq!(unknown.as_bytes(), None);

    let ota = pkg.dispatch_app_data(&[CMD_UPDATE_STATUS]).unwrap();
    assert_eq!(ota.as_bytes().map(<[u8]>::len), Some(12));
    assert_eq!(pkg.stop(), vescpkg_rs::PackageStopDisposition::Drop);
}

#[test]
fn selective_values_poll_replies_with_telemetry_and_defers_to_enter_ota() {
    use vesc_protocol::telemetry::{
        SelectiveValuesLcm, VALUES_SETUP_LCM_FRAME_LEN, VALUES_SETUP_LCM_MASK,
        VALUES_SETUP_LCM_PAYLOAD_LEN,
    };

    let mut state = BridgeState::new();
    let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    assert_eq!(
        state.process_rx_until_action(&poll, &mut offset, &mut tx),
        TxAction::ReplySelectiveValues
    );

    let reply = SelectiveValuesLcm::try_from_telemetry_f32(0.25, 0.0, 0.0, 54.6, 0.72, false, 0)
        .expect("finite telemetry encodes");
    let frame = reply.encode_frame();
    assert_eq!(frame.len(), VALUES_SETUP_LCM_FRAME_LEN);
    let body = vesc_protocol::parse_short_frame(&frame).expect("valid short frame");
    assert_eq!(body.len(), VALUES_SETUP_LCM_PAYLOAD_LEN);
    assert_eq!(
        body[0],
        vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE
    );
    assert_eq!(&body[1..5], &VALUES_SETUP_LCM_MASK.to_be_bytes());
    assert_eq!(i32::from_be_bytes(body[5..9].try_into().unwrap()), 25);
    assert_eq!(i16::from_be_bytes(body[9..11].try_into().unwrap()), 0);
    assert_eq!(i32::from_be_bytes(body[11..15].try_into().unwrap()), 0);
    assert_eq!(u16::from_be_bytes(body[15..17].try_into().unwrap()), 546);
    assert_eq!(u16::from_be_bytes(body[17..19].try_into().unwrap()), 720);
    assert_eq!(body[19], 0);

    // Non-finite motor telemetry fails closed.
    assert_eq!(
        SelectiveValuesLcm::try_from_telemetry_f32(f32::NAN, 0.0, 0.0, 54.6, 0.72, false, 0),
        None
    );

    // Unavailable battery fraction encodes sentinel u16::MAX.
    assert_eq!(
        SelectiveValuesLcm::try_from_telemetry_f32(0.25, 0.0, 0.0, 54.6, 1.2, false, 0)
            .expect("battery sentinel keeps reply valid")
            .battery_permille,
        u16::MAX
    );

    // Active fault with zero wire code normalizes to 1.
    assert_eq!(
        SelectiveValuesLcm::try_from_telemetry_f32(0.25, 0.0, 0.0, 54.6, 0.72, true, 0)
            .expect("active fault encodes")
            .fault,
        1
    );

    // Queued ENTER_OTA takes priority over replying with telemetry.
    let mut reply = [0_u8; MAX_REPLY_LEN];
    arm_update_via_commands(&mut state, &support::valid_image(9, 0x5a));
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
        Some(2)
    );
    offset = 0;
    assert!(matches!(
        state.process_rx_until_action(&poll, &mut offset, &mut tx),
        TxAction::EnterOta
    ));
}

#[test]
fn footpad_state_checks_thresholds_and_fails_closed() {
    use refloat_protocol::FootpadState;

    assert_eq!(
        FootpadState::from_adc(Some(0.1), Some(0.2), FOOTPAD_ACTIVE_VOLTS),
        FootpadState::None
    );
    assert_eq!(
        FootpadState::from_adc(Some(1.5), Some(0.2), FOOTPAD_ACTIVE_VOLTS),
        FootpadState::Left
    );
    assert_eq!(
        FootpadState::from_adc(Some(0.2), Some(2.8), FOOTPAD_ACTIVE_VOLTS),
        FootpadState::Right
    );
    assert_eq!(
        FootpadState::from_adc(Some(2.5), Some(2.5), FOOTPAD_ACTIVE_VOLTS),
        FootpadState::Both
    );
    assert_eq!(
        FootpadState::from_adc(None, Some(0.0), FOOTPAD_ACTIVE_VOLTS),
        FootpadState::Both
    );
    assert_eq!(
        FootpadState::from_adc(Some(f32::NAN), Some(0.0), FOOTPAD_ACTIVE_VOLTS),
        FootpadState::Both
    );
    assert_eq!(
        FootpadState::from_adc(Some(-0.1), Some(0.0), FOOTPAD_ACTIVE_VOLTS),
        FootpadState::Both
    );
    assert_eq!(
        FootpadState::from_adc(Some(0.1), Some(0.2), -1.0),
        FootpadState::Both
    );
}

#[test]
fn refloat_poll_reply_encodes_live_telemetry_and_fails_closed_on_motion_or_fault() {
    use refloat_protocol::{
        FootpadState, LcmMotorSample, LcmPollReply, LcmStationaryThresholds, RefloatState,
    };

    let mut state = BridgeState::new();
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    assert_eq!(
        state.process_rx_until_action(&lcm_core::UNIVERSAL_LCM_POLL_FRAME, &mut offset, &mut tx),
        TxAction::ReplyRefloatPoll
    );

    let parked = LcmMotorSample {
        input_current_amps: 0.2,
        duty_ratio: 0.0,
        erpm: 0.0,
        input_volts: 62.6,
        fault_active: false,
        fault_wire_code: 0,
    };
    let decode_active = |sample: LcmMotorSample, pads: FootpadState| {
        let reply = sample.try_to_poll_reply(pads, LcmStationaryThresholds::DEFAULT)?;
        let mut buf = [0_u8; MAX_TX_CHUNK];
        let len = refloat_protocol::encode_lcm_poll_reply_frame_into(&reply, &mut buf).ok()?;
        let body = vesc_protocol::parse_short_frame(&buf[..len])?;
        match refloat_protocol::decode_lcm_poll_payload(body).ok()? {
            LcmPollReply::Active(s) => Some((
                s.flags().state,
                s.flags().footpad,
                s.flags().handtest,
                s.decivolts(),
                s.erpm(),
                s.input_amps(),
                s.fault(),
            )),
            LcmPollReply::Disabled => None,
        }
    };

    assert_eq!(
        decode_active(parked, FootpadState::None),
        Some((
            RefloatState::FaultStartup,
            FootpadState::None,
            false,
            626,
            0,
            0,
            0
        ))
    );
    assert_eq!(
        decode_active(
            LcmMotorSample {
                erpm: 150.0,
                ..parked
            },
            FootpadState::None
        )
        .map(|s| s.0),
        Some(RefloatState::Startup)
    );
    assert_eq!(
        decode_active(
            LcmMotorSample {
                fault_active: true,
                fault_wire_code: 0,
                ..parked
            },
            FootpadState::None,
        )
        .map(|s| (s.0, s.6)),
        Some((RefloatState::Startup, 1))
    );
    assert_eq!(
        decode_active(
            LcmMotorSample {
                input_volts: 0.0,
                ..parked
            },
            FootpadState::None
        ),
        None
    );
    assert_eq!(
        decode_active(
            LcmMotorSample {
                erpm: f32::NAN,
                ..parked
            },
            FootpadState::None
        ),
        None
    );
}

fn default_settings_snapshot() -> lcm_protocol::settings::SettingsSnapshot {
    use lcm_protocol::settings;
    settings::SettingsSnapshot::try_new(settings::SettingsSnapshotFields {
        guard_flags: settings::GUARD_CAN_WRITE
            | settings::GUARD_TELEMETRY_FRESH
            | settings::GUARD_STATIONARY
            | settings::GUARD_PREFS_SAVED,
        pref_flags: settings::PREF_BEEP
            | settings::PREF_HEADLIGHTS
            | settings::PREF_STATUS_LEDS
            | settings::PREF_DUTY_ALERTS
            | settings::PREF_IDLE_TIMEOUT,
        headlight_preset: 0,
        headlight_brightness: 100,
        idle_effect: 2,
        ride_effect: 5,
        duty_alert_pct: 70,
        personal_color_hue: 142,
    })
    .unwrap_or_default()
}

fn bridge_update_frame(page: u8, version: u32) -> [u8; lcm_protocol::update::REQUEST_LEN] {
    let mut frame = [0_u8; lcm_protocol::update::REQUEST_LEN];
    frame[2..7].copy_from_slice(&lcm_protocol::update::FRAME_PREFIX);
    frame[7] = 0;
    frame[8] = page;
    frame[9..13].copy_from_slice(&version.to_le_bytes());
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
}

fn process_bridge_update_frame(state: &mut BridgeState, frame: &[u8]) -> TxAction {
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    state.process_rx_until_action(frame, &mut offset, &mut tx)
}

fn prime_bridge_settings_cache(
    state: &mut BridgeState,
    snapshot: lcm_protocol::settings::SettingsSnapshot,
) {
    use lcm_protocol::settings;

    state.set_uart_status(UartStatus::Ready);
    let mut reply = [0_u8; MAX_REPLY_LEN];
    assert_eq!(
        handle_command(state, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    let seq = reply[2];
    let app_poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    assert_eq!(
        state.process_rx_until_action(&app_poll, &mut offset, &mut tx),
        TxAction::SettingsRequest { seq }
    );
    state.record_settings_sent(seq, u16::try_from(settings::REQUEST_FRAME_LEN).unwrap());
    let mut response = [0_u8; settings::RESPONSE_FRAME_LEN];
    assert!(settings::encode_response_into(
        settings::SettingsResponse {
            seq,
            status: settings::SettingsStatus::Ok,
            snapshot,
        },
        &mut response
    ));
    offset = 0;
    assert_eq!(
        state.process_rx_until_action(&response, &mut offset, &mut tx),
        TxAction::ReplySelectiveValues
    );
}

#[test]
fn loading_expiry_reset_and_ui_reopen_preserve_settings_cache() {
    let mut state = BridgeState::new();
    prime_bridge_settings_cache(&mut state, default_settings_snapshot());
    let mut reply = [0_u8; MAX_REPLY_LEN];

    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
        Some(2)
    );
    state.tick_ui(30_000);
    state.tick_ui(30_000);
    state.tick_ui(30_000);
    assert_eq!(state.update_snapshot().state, OtaState::Idle);
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!(reply[4], 1);

    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
        Some(2)
    );
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_RESET], &mut reply),
        Some(2)
    );
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!(reply[4], 1);

    assert_eq!(
        handle_command(&mut state, &[CMD_UI_SESSION, 0], &mut reply),
        Some(5)
    );
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!(reply[4], 1);
}

#[test]
fn settings_cache_is_cleared_at_first_send_even_if_update_is_aborted() {
    let mut state = BridgeState::new();
    prime_bridge_settings_cache(&mut state, default_settings_snapshot());
    let image = support::valid_image(19, 0x5a);
    arm_update_via_commands(&mut state, &image);

    let frame = bridge_update_frame(0, 1);
    let TxAction::SendPage { generation, page } = process_bridge_update_frame(&mut state, &frame)
    else {
        panic!("expected first firmware page response");
    };
    state.record_update_sent(
        generation,
        page,
        u16::try_from(lcm_protocol::update::RESPONSE_LEN).unwrap(),
    );
    assert_eq!(state.update_snapshot().state, OtaState::Sending);

    let mut reply = [0_u8; MAX_REPLY_LEN];
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_RESET], &mut reply),
        Some(2)
    );
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!(reply[4], 0);
}

type SettingsResponseFrame = [u8; lcm_protocol::settings::RESPONSE_FRAME_LEN];

const SETTINGS_TEST_APP_POLL: [u8; 10] = [0x02, 0x05, 51, 0, 1, 1, 0xb8, 0xc0, 0xee, 3];

fn bridge_ui_poll(state: &mut BridgeState, token: u16, reply: &mut [u8; MAX_REPLY_LEN]) {
    let token_bytes = token.to_le_bytes();
    let packet = [CMD_UI_SESSION, 1, token_bytes[0], token_bytes[1]];
    assert_eq!(handle_command(state, &packet, reply), Some(37));
}

fn prime_ui_settings(
    state: &mut BridgeState,
    snapshot: lcm_protocol::settings::SettingsSnapshot,
) -> (u16, SettingsResponseFrame) {
    use lcm_protocol::settings;

    state.set_uart_status(UartStatus::Ready);
    let mut reply = [0_u8; MAX_REPLY_LEN];
    assert_eq!(
        handle_command(state, &[CMD_UI_SESSION, 0], &mut reply),
        Some(5)
    );
    let token = u16::from_le_bytes([reply[3], reply[4]]);
    let token_bytes = token.to_le_bytes();
    let read = [
        CMD_UI_SESSION,
        3,
        token_bytes[0],
        token_bytes[1],
        1,
        4,
        0,
        0,
        0,
    ];
    assert_eq!(handle_command(state, &read, &mut reply), Some(6));

    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    let TxAction::SettingsRequest { seq } =
        state.process_rx_until_action(&SETTINGS_TEST_APP_POLL, &mut offset, &mut tx)
    else {
        panic!("expected initial settings request");
    };
    state.record_settings_sent(seq, u16::try_from(settings::REQUEST_FRAME_LEN).unwrap());
    let mut response = [0_u8; settings::RESPONSE_FRAME_LEN];
    assert!(settings::encode_response_into(
        settings::SettingsResponse {
            seq,
            status: settings::SettingsStatus::Ok,
            snapshot,
        },
        &mut response
    ));
    offset = 0;
    assert_eq!(
        state.process_rx_until_action(&response, &mut offset, &mut tx),
        TxAction::ReplySelectiveValues
    );
    state.tick_ui(1);
    bridge_ui_poll(state, token, &mut reply);
    assert_eq!(reply[24], 1);
    assert_eq!(reply[34] & 0x14, 0x14);
    (token, response)
}

fn complete_bridge_update(state: &mut BridgeState, version: u32) {
    let image = support::valid_image(version, 0x5a);
    arm_update_via_commands(state, &image);
    for page_index in 0..lcm_protocol::update::APP_PAGES_U8 {
        let frame = bridge_update_frame(page_index, 1);
        let TxAction::SendPage { generation, page } = process_bridge_update_frame(state, &frame)
        else {
            panic!("expected firmware page response");
        };
        state.record_update_sent(
            generation,
            page,
            u16::try_from(lcm_protocol::update::RESPONSE_LEN).unwrap(),
        );
    }
    assert_eq!(
        process_bridge_update_frame(
            state,
            &bridge_update_frame(lcm_protocol::update::DONE_PAGE_INDEX, version)
        ),
        TxAction::None
    );
    assert_eq!(state.update_snapshot().state, OtaState::Done);
}

fn assert_settings_cache_was_invalidated(
    state: &mut BridgeState,
    token: u16,
    old_response: &SettingsResponseFrame,
) {
    let mut reply = [0_u8; MAX_REPLY_LEN];
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    assert_eq!(
        state.process_rx_until_action(old_response, &mut offset, &mut tx),
        TxAction::ReplySelectiveValues
    );
    assert_eq!(
        handle_command(state, &[CMD_SETTINGS_SET, 1, 3], &mut reply),
        Some(3)
    );
    assert_eq!(reply[1], u8::from(crate::protocol::SettingsAck::NotRead));
    assert_eq!(
        handle_command(state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!(reply[4], 0);
    state.tick_ui(1);
    bridge_ui_poll(state, token, &mut reply);
    assert_eq!(reply[24], 0);
    assert_eq!(reply[34] & 0x14, 0);
}

fn assert_unanswered_ui_read_retries(state: &mut BridgeState, token: u16) {
    use lcm_protocol::settings;

    let mut reply = [0_u8; MAX_REPLY_LEN];
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let token_bytes = token.to_le_bytes();
    let read = [
        CMD_UI_SESSION,
        3,
        token_bytes[0],
        token_bytes[1],
        2,
        4,
        0,
        0,
        0,
    ];
    assert_eq!(handle_command(state, &read, &mut reply), Some(6));
    assert_eq!(reply[2], 0);
    let mut offset = 0;
    let TxAction::SettingsRequest { seq } =
        state.process_rx_until_action(&SETTINGS_TEST_APP_POLL, &mut offset, &mut tx)
    else {
        panic!("expected a fresh settings request");
    };
    state.record_settings_sent(seq, u16::try_from(settings::REQUEST_FRAME_LEN).unwrap());
    for _ in 0..6 {
        offset = 0;
        let _ = state.process_rx_until_action(&SETTINGS_TEST_APP_POLL, &mut offset, &mut tx);
    }
    assert_eq!(
        handle_command(state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!((reply[1], reply[4]), (1, 0));
    offset = 0;
    assert_eq!(
        state.process_rx_until_action(&SETTINGS_TEST_APP_POLL, &mut offset, &mut tx),
        TxAction::SettingsRequest { seq }
    );
    state.record_settings_sent(seq, u16::try_from(settings::REQUEST_FRAME_LEN).unwrap());
    for _ in 0..6 {
        offset = 0;
        let _ = state.process_rx_until_action(&SETTINGS_TEST_APP_POLL, &mut offset, &mut tx);
    }
    assert_eq!(
        handle_command(state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!((reply[1], reply[4]), (5, 0));
}

#[test]
fn completed_update_invalidates_old_settings_and_retries_a_new_read() {
    let mut state = BridgeState::new();
    let (token, old_response) = prime_ui_settings(&mut state, default_settings_snapshot());
    complete_bridge_update(&mut state, 19);
    assert_settings_cache_was_invalidated(&mut state, token, &old_response);
    assert_unanswered_ui_read_retries(&mut state, token);
}

#[test]
fn settings_roundtrip_stale_drop_cancel_and_mutual_exclusion() {
    use lcm_protocol::settings;

    let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
    let mut state = BridgeState::new();
    let mut reply = [0_u8; MAX_REPLY_LEN];
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let snap = default_settings_snapshot();

    // UART not ready rejects settings requests; SET before GET returns NotRead (4).
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    assert_eq!(&reply[..3], &[CMD_SETTINGS_GET, 3, 0]);
    state.set_uart_status(UartStatus::Ready);
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_SET, 5, 0], &mut reply),
        Some(3)
    );
    assert_eq!(&reply[..3], &[CMD_SETTINGS_SET, 4, 0]);

    // Queue GET and confirm mutual exclusion with firmware updates.
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    let seq = reply[2];
    assert_eq!(reply[1], 0);
    assert_ne!(seq, 0);
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    assert_eq!(reply[1], 2);
    assert_eq!(
        handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
        Some(2)
    );
    assert_eq!(&reply[..2], &[CMD_UPDATE_BEGIN, 1]);

    let mut offset = 0;
    let TxAction::SettingsRequest { seq: tx_seq } =
        state.process_rx_until_action(&poll, &mut offset, &mut tx)
    else {
        panic!("expected SettingsRequest");
    };
    assert_eq!(tx_seq, seq);
    state.record_settings_sent(tx_seq, u16::try_from(settings::REQUEST_FRAME_LEN).unwrap());

    // Stale sequence reply is dropped while still answering cmd 51 telemetry.
    let mut resp = [0_u8; settings::RESPONSE_FRAME_LEN];
    assert!(settings::encode_response_into(
        settings::SettingsResponse {
            seq: seq.wrapping_add(1),
            status: settings::SettingsStatus::Ok,
            snapshot: snap,
        },
        &mut resp
    ));
    offset = 0;
    assert_eq!(
        state.process_rx_until_action(&resp, &mut offset, &mut tx),
        TxAction::ReplySelectiveValues
    );
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!((reply[1], reply[4]), (2, 0));

    // Matching reply completes GET.
    assert!(settings::encode_response_into(
        settings::SettingsResponse {
            seq,
            status: settings::SettingsStatus::Ok,
            snapshot: snap,
        },
        &mut resp
    ));
    offset = 0;
    assert_eq!(
        state.process_rx_until_action(&resp, &mut offset, &mut tx),
        TxAction::ReplySelectiveValues
    );
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!((reply[1], reply[2], reply[4], reply[5]), (3, seq, 1, 0));
    assert_eq!((reply[10], reply[11], reply[13]), (2, 5, 142));
}

#[test]
fn settings_cancel_invalid_and_ota_exclusion() {
    use lcm_protocol::settings;

    let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
    let mut state = BridgeState::new();
    let mut reply = [0_u8; MAX_REPLY_LEN];
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let snap = default_settings_snapshot();
    state.set_uart_status(UartStatus::Ready);

    // Prime a real snapshot first.
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    let seq = reply[2];
    let mut offset = 0;
    let _ = state.process_rx_until_action(&poll, &mut offset, &mut tx);
    state.record_settings_sent(seq, u16::try_from(settings::REQUEST_FRAME_LEN).unwrap());
    let mut resp = [0_u8; settings::RESPONSE_FRAME_LEN];
    assert!(settings::encode_response_into(
        settings::SettingsResponse {
            seq,
            status: settings::SettingsStatus::Ok,
            snapshot: snap,
        },
        &mut resp
    ));
    offset = 0;
    let _ = state.process_rx_until_action(&resp, &mut offset, &mut tx);

    // Invalid SET rejected (5), including Get via SET and out-of-range bar preview.
    for bad in [
        [CMD_SETTINGS_SET, 3, 75],
        [CMD_SETTINGS_SET, 0, 0],
        [CMD_SETTINGS_SET, 2, 0x80 | settings::EFFECT_COUNT],
    ] {
        assert_eq!(handle_command(&mut state, &bad, &mut reply), Some(3));
        assert_eq!(reply[1], 5);
    }
    // New preview and personal-color commands queue cleanly.
    for valid in [
        [CMD_SETTINGS_SET, 2, 0x80 | 4],
        [CMD_SETTINGS_SET, 2, 0xff],
        [CMD_SETTINGS_SET, 7, 180],
        [CMD_SETTINGS_SET, 8, 90],
    ] {
        assert_eq!(handle_command(&mut state, &valid, &mut reply), Some(3));
        assert_eq!(reply[1], 0);
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_CANCEL], &mut reply),
            Some(2)
        );
    }
    // Cancel invalidates in-flight seq.
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_SET, 1, 3], &mut reply),
        Some(3)
    );
    let cancelled_seq = reply[2];
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_CANCEL], &mut reply),
        Some(2)
    );
    assert!(settings::encode_response_into(
        settings::SettingsResponse {
            seq: cancelled_seq,
            status: settings::SettingsStatus::Ok,
            snapshot: settings::SettingsSnapshot::try_new(settings::SettingsSnapshotFields {
                guard_flags: snap.guard_flags(),
                pref_flags: snap.pref_flags(),
                headlight_preset: 3,
                headlight_brightness: 15,
                idle_effect: snap.idle_effect(),
                ride_effect: snap.ride_effect(),
                duty_alert_pct: snap.duty_alert_pct(),
                personal_color_hue: snap.personal_color_hue(),
            },)
            .unwrap_or_default(),
        },
        &mut resp
    ));
    offset = 0;
    assert_eq!(
        state.process_rx_until_action(&resp, &mut offset, &mut tx),
        TxAction::ReplySelectiveValues
    );
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!((reply[1], reply[8]), (0, 0));

    // Armed OTA rejects settings requests.
    arm_update_via_commands(&mut state, &support::valid_image(9, 0x5a));
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    assert_eq!(reply[1], 1);
}

#[test]
fn settings_detects_timeout_and_unsupported_firmware() {
    use lcm_protocol::settings;

    let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
    let mut reply = [0_u8; MAX_REPLY_LEN];
    let mut tx = [0_u8; MAX_TX_CHUNK];

    // Fresh bridge with app polls flowing but no 0xfc reply retries once before Unsupported (5).
    let mut old_fw = BridgeState::new();
    old_fw.set_uart_status(UartStatus::Ready);
    assert_eq!(
        handle_command(&mut old_fw, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    let old_seq = reply[2];
    let mut offset = 0;
    let _ = old_fw.process_rx_until_action(&poll, &mut offset, &mut tx);
    old_fw.record_settings_sent(old_seq, u16::try_from(settings::REQUEST_FRAME_LEN).unwrap());
    for _ in 0..6 {
        offset = 0;
        assert_eq!(
            old_fw.process_rx_until_action(&poll, &mut offset, &mut tx),
            TxAction::ReplySelectiveValues
        );
    }
    assert_eq!(
        handle_command(&mut old_fw, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!(reply[1], 1);
    let retry_seq = reply[2];
    assert_eq!(retry_seq, old_seq);

    offset = 0;
    let TxAction::SettingsRequest { seq: tx_seq } =
        old_fw.process_rx_until_action(&poll, &mut offset, &mut tx)
    else {
        panic!("expected retried SettingsRequest");
    };
    assert_eq!(tx_seq, retry_seq);
    old_fw.record_settings_sent(
        retry_seq,
        u16::try_from(settings::REQUEST_FRAME_LEN).unwrap(),
    );
    for _ in 0..6 {
        offset = 0;
        assert_eq!(
            old_fw.process_rx_until_action(&poll, &mut offset, &mut tx),
            TxAction::ReplySelectiveValues
        );
    }
    assert_eq!(
        handle_command(&mut old_fw, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!(reply[1], 5);

    // Supported firmware that stops replying -> Timeout (4).
    let mut state = BridgeState::new();
    state.set_uart_status(UartStatus::Ready);
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    let seq = reply[2];
    offset = 0;
    let _ = state.process_rx_until_action(&poll, &mut offset, &mut tx);
    state.record_settings_sent(seq, u16::try_from(settings::REQUEST_FRAME_LEN).unwrap());
    let mut resp = [0_u8; settings::RESPONSE_FRAME_LEN];
    assert!(settings::encode_response_into(
        settings::SettingsResponse {
            seq,
            status: settings::SettingsStatus::Ok,
            snapshot: default_settings_snapshot(),
        },
        &mut resp
    ));
    offset = 0;
    let _ = state.process_rx_until_action(&resp, &mut offset, &mut tx);

    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
        Some(3)
    );
    let timeout_seq = reply[2];
    offset = 0;
    let _ = state.process_rx_until_action(&poll, &mut offset, &mut tx);
    state.record_settings_sent(
        timeout_seq,
        u16::try_from(settings::REQUEST_FRAME_LEN).unwrap(),
    );
    for _ in 0..600 {
        state.tick_settings();
    }
    assert_eq!(
        handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
        Some(14)
    );
    assert_eq!(reply[1], 4);
}

#[test]
fn uart_read_chunk_distinguishes_empty_short_and_errors() {
    let mut buf = [0_u8; UART_RX_CHUNK_LEN];

    assert_eq!(
        LcmBridgeWorker::read_uart_chunk_with(|| Ok(None), &mut buf),
        (0, None)
    );

    let mut short = [Ok(Some(0x02)), Ok(Some(0x03)), Ok(None)].into_iter();
    assert_eq!(
        LcmBridgeWorker::read_uart_chunk_with(|| short.next().unwrap_or(Ok(None)), &mut buf),
        (2, None)
    );
    assert_eq!(&buf[..2], &[0x02, 0x03]);

    let mut partial_err = [Ok(Some(0xaa)), Err(UartError::InvalidRead)].into_iter();
    assert_eq!(
        LcmBridgeWorker::read_uart_chunk_with(|| partial_err.next().unwrap_or(Ok(None)), &mut buf),
        (1, Some(UartError::InvalidRead))
    );
    assert_eq!(buf[0], 0xaa);

    assert_eq!(
        LcmBridgeWorker::read_uart_chunk_with(|| Err(UartError::Unavailable), &mut buf),
        (0, Some(UartError::Unavailable))
    );
}

#[test]
fn uart_write_all_bounded_reports_partial_counts_and_errors() {
    let data = [1_u8, 2, 3, 4, 5];

    let mut calls = 0_usize;
    let written = LcmBridgeWorker::write_all_bounded_with(
        |chunk| {
            calls += 1;
            Ok(if calls == 1 { 2 } else { chunk.len() })
        },
        &data,
    );
    assert_eq!(written, (5, None));

    let mut zero_calls = 0_usize;
    let zero_stop = LcmBridgeWorker::write_all_bounded_with(
        |_| {
            zero_calls += 1;
            Ok(if zero_calls == 1 { 2 } else { 0 })
        },
        &data,
    );
    assert_eq!(zero_stop, (2, None));

    let mut err_calls = 0_usize;
    let partial_err = LcmBridgeWorker::write_all_bounded_with(
        |_| {
            err_calls += 1;
            if err_calls == 1 {
                Ok(3)
            } else {
                Err(UartError::Rejected)
            }
        },
        &data,
    );
    assert_eq!(partial_err, (3, Some(UartError::Rejected)));

    assert_eq!(
        LcmBridgeWorker::write_all_bounded_with(|_| Err(UartError::Unavailable), &data),
        (0, Some(UartError::Unavailable))
    );
}

#[test]
fn uart_health_tracks_persistent_errors_and_resets_on_healthy_io() {
    let mut health = UartHealth::new();

    // Empty/short reads and a single transient read error do not drop the link.
    assert_eq!(health.record_read(None), None);
    assert_eq!(health.record_read(Some(UartError::InvalidRead)), None);
    assert_eq!(health.record_read(None), None);
    assert_eq!(health.rx_errors, 0);

    // Three consecutive non-fatal read errors trigger reacquisition as Rejected.
    assert_eq!(health.record_read(Some(UartError::InvalidRead)), None);
    assert_eq!(health.record_read(Some(UartError::InvalidRead)), None);
    assert_eq!(
        health.record_read(Some(UartError::InvalidRead)),
        Some(UartStatus::Rejected)
    );
    assert_eq!(health.rx_errors, 0);

    // Healthy reads and zero-byte writes do not clear pending write errors.
    assert_eq!(health.record_write(0, Some(UartError::Rejected)), None);
    assert_eq!(health.record_read(None), None);
    assert_eq!(health.record_write(0, None), None);
    assert_eq!(health.record_write(0, Some(UartError::Rejected)), None);
    assert_eq!(health.record_read(None), None);
    assert_eq!(
        health.record_write(0, Some(UartError::Rejected)),
        Some(UartStatus::Rejected)
    );
    assert_eq!(health.tx_errors, 0);

    // A successful nonzero write clears the TX error streak.
    assert_eq!(health.record_write(0, Some(UartError::Rejected)), None);
    assert_eq!(health.record_write(4, None), None);
    assert_eq!(health.tx_errors, 0);

    // Unavailable is immediately fatal on either direction.
    assert_eq!(
        health.record_read(Some(UartError::Unavailable)),
        Some(UartStatus::Unavailable)
    );
    assert_eq!(
        health.record_write(0, Some(UartError::Unavailable)),
        Some(UartStatus::Unavailable)
    );
}

#[test]
fn worker_transitions_to_unavailable_on_uart_error_and_recovers_to_ready() {
    let fw = FirmwareTest::new();
    fw.set_uart_available(true);
    let pkg = fw.start_package::<LcmBridgePackage>().unwrap();
    let mut worker = pkg.spawn_worker_harness::<LcmBridgeWorker>(()).unwrap();

    let status_byte = || {
        let reply = pkg.dispatch_app_data(&[CMD_STATUS]).unwrap();
        reply.as_bytes().unwrap()[1]
    };

    assert_eq!(status_byte(), UartStatus::Ready.id());
    assert_eq!(
        worker.step(),
        Some(Duration::from_millis(u64::from(IDLE_POLL_INTERVAL_MS)))
    );
    assert_eq!(status_byte(), UartStatus::Ready.id());

    // Losing UART capability drops Ready -> Acquiring and updates status immediately.
    fw.set_uart_available(false);
    assert_eq!(worker.step(), Some(UNAVAILABLE_POLL_INTERVAL));
    assert_eq!(status_byte(), UartStatus::Unavailable.id());

    // Restoring UART recovers to Ready after the retry backoff interval.
    fw.set_uart_available(true);
    for _ in 0..UART_RETRY_POLLS - 1 {
        assert_eq!(worker.step(), Some(UNAVAILABLE_POLL_INTERVAL));
        assert_eq!(status_byte(), UartStatus::Unavailable.id());
    }
    assert_eq!(worker.step(), Some(UNAVAILABLE_POLL_INTERVAL));
    assert_eq!(status_byte(), UartStatus::Ready.id());
    assert_eq!(
        worker.step(),
        Some(Duration::from_millis(u64::from(IDLE_POLL_INTERVAL_MS)))
    );

    drop(worker);
    assert_eq!(pkg.stop(), vescpkg_rs::PackageStopDisposition::Drop);
}

#[cfg(not(target_arch = "arm"))]
mod properties;
