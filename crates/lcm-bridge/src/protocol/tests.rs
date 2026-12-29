use super::*;

#[test]
fn parses_all_valid_commands_and_rejects_malformed_inputs() {
    assert_eq!(Command::parse(&[]), None);
    assert_eq!(Command::parse(&[0x99]), None);

    assert_eq!(Command::parse(&[CMD_STATUS]), Some(Command::Status));
    assert_eq!(Command::parse(&[CMD_STATUS, 0]), None);

    assert_eq!(
        Command::parse(&[CMD_SEND_RAW]),
        Some(Command::SendRaw(&[][..]))
    );
    assert_eq!(
        Command::parse(&[CMD_SEND_RAW, 1, 2, 3]),
        Some(Command::SendRaw(&[1, 2, 3][..]))
    );

    assert_eq!(Command::parse(&[CMD_DRAIN_RX]), Some(Command::DrainRx));
    assert_eq!(Command::parse(&[CMD_DRAIN_RX, 1]), None);

    assert_eq!(Command::parse(&[CMD_RESET]), Some(Command::Reset));
    assert_eq!(Command::parse(&[CMD_RESET, 1]), None);

    assert_eq!(
        Command::parse(&[CMD_OTA_BEGIN, 1, 0x78, 0x56, 0x34, 0x12]),
        Some(Command::OtaBegin(Ok((
            SlotId::B,
            ImageVersion::try_new(0x1234_5678).unwrap(),
        ))))
    );
    assert_eq!(
        Command::parse(&[CMD_OTA_BEGIN, 2, 1, 0, 0, 0]),
        Some(Command::OtaBegin(Err(OtaBeginError::InvalidArgs)))
    );
    assert_eq!(
        Command::parse(&[CMD_OTA_BEGIN, 0, 0, 0, 0, 0]),
        Some(Command::OtaBegin(Err(OtaBeginError::InvalidArgs)))
    );
    assert_eq!(Command::parse(&[CMD_OTA_BEGIN, 1, 0, 0, 0]), None);
    assert_eq!(Command::parse(&[CMD_OTA_BEGIN, 1, 0, 0, 0, 0, 0]), None);

    assert_eq!(
        Command::parse(&[CMD_OTA_PAGE, 7, 0xaa, 0xbb]),
        Some(Command::OtaPage {
            page: PageIndex::try_new(7),
            data: &[0xaa, 0xbb][..],
        })
    );
    assert_eq!(
        Command::parse(&[CMD_OTA_PAGE, 32, 0xaa]),
        Some(Command::OtaPage {
            page: None,
            data: &[0xaa][..],
        })
    );
    assert_eq!(Command::parse(&[CMD_OTA_PAGE]), None);

    assert_eq!(
        Command::parse(&[CMD_OTA_ARM, 0x12, 0x34]),
        Some(Command::OtaArm {
            expected_crc: 0x1234,
        })
    );
    assert_eq!(Command::parse(&[CMD_OTA_ARM, 0x12]), None);
    assert_eq!(Command::parse(&[CMD_OTA_ARM, 0x12, 0x34, 0x56]), None);

    assert_eq!(Command::parse(&[CMD_OTA_STATUS]), Some(Command::OtaStatus));
    assert_eq!(Command::parse(&[CMD_OTA_STATUS, 0]), None);
}

#[test]
fn parses_stage0_commands_and_rejects_malformed_inputs() {
    assert_eq!(
        Command::parse(&[CMD_STAGE0_BEGIN]),
        Some(Command::Stage0(Stage0Command::Begin))
    );
    assert_eq!(Command::parse(&[CMD_STAGE0_BEGIN, 0]), None);
    assert_eq!(
        Command::parse(&[CMD_STAGE0_PAGE, 107, 0xaa]),
        Some(Command::Stage0(Stage0Command::Page {
            page: lcm_protocol::stage0::Stage0PageIndex::try_new(107),
            data: None,
        }))
    );
    let mut valid_stage0_page = [0xaa_u8; 2 + PAGE_SIZE];
    valid_stage0_page[0] = CMD_STAGE0_PAGE;
    valid_stage0_page[1] = 107;
    assert_eq!(
        Command::parse(&valid_stage0_page),
        Some(Command::Stage0(Stage0Command::Page {
            page: lcm_protocol::stage0::Stage0PageIndex::try_new(107),
            data: Some(&[0xaa_u8; PAGE_SIZE]),
        }))
    );
    assert_eq!(
        Command::parse(&[CMD_STAGE0_PAGE, 108]),
        Some(Command::Stage0(Stage0Command::Page {
            page: None,
            data: None,
        }))
    );
    assert_eq!(
        Command::parse(&[CMD_STAGE0_PAGE]),
        Some(Command::Stage0(Stage0Command::Page {
            page: None,
            data: None,
        }))
    );
    assert_eq!(
        Command::parse(&[CMD_STAGE0_ARM, 1, 2, 3, 4, 0x12, 0x34]),
        Some(Command::Stage0(Stage0Command::Arm {
            crc32: 0x0403_0201,
            crc16: 0x1234,
        }))
    );
    assert_eq!(Command::parse(&[CMD_STAGE0_ARM, 1, 2]), None);
    assert_eq!(
        Command::parse(&[CMD_STAGE0_STATUS]),
        Some(Command::Stage0(Stage0Command::Status))
    );
    assert_eq!(
        Command::parse(&[CMD_STAGE0_ENTER_OTA]),
        Some(Command::Stage0(Stage0Command::EnterOta))
    );
    assert_eq!(
        Command::parse(&[CMD_STAGE0_RESET]),
        Some(Command::Stage0(Stage0Command::Reset))
    );
}

#[test]
fn encode_ack_and_status_enforces_bounds_without_panicking() {
    let mut ack = [0xa5_u8; ACK_LEN];
    assert_eq!(encode_ack(&mut ack, CMD_RESET, 0), ACK_LEN);
    assert_eq!(ack, [CMD_RESET, 0]);

    let status = StatusSnapshot {
        uart_status: UartStatus::Ready,
        rx_bytes: 0x0102_0304,
        tx_bytes: 0x0506_0708,
        rx_frames: 0x090a_0b0c,
        last_frame: &[0x02, 0x01, 0xaa, 0xbb, 0xcc, 0x03],
    };
    let mut tiny = [0xa5_u8; STATUS_HEADER_LEN + 5];
    assert_eq!(encode_status(&mut tiny, &status), None);
    assert!(tiny.iter().all(|&b| b == 0xa5));

    let mut exact = [0xa5_u8; STATUS_HEADER_LEN + 6];
    assert_eq!(encode_status(&mut exact, &status), Some(exact.len()));
    assert_eq!(
        exact,
        [
            CMD_STATUS,
            UartStatus::Ready.id(),
            0x04,
            0x03,
            0x02,
            0x01,
            0x08,
            0x07,
            0x06,
            0x05,
            0x0c,
            0x0b,
            0x0a,
            0x09,
            6,
            0x02,
            0x01,
            0xaa,
            0xbb,
            0xcc,
            0x03,
        ]
    );
}

#[test]
fn parses_recovery_request_and_confirm_and_encodes_response() {
    use vesc_protocol::seal_short_frame;

    let mut req = [0_u8; REQUEST_LEN];
    req[2..7].copy_from_slice(&FRAME_PREFIX);
    req[7] = 1;
    req[8] = 5;
    req[9..13].copy_from_slice(&42_u32.to_le_bytes());
    assert!(seal_short_frame(&mut req));

    let header = RequestHeader {
        slot: SlotId::B,
        page: RequestedPage::try_from_u8(5).unwrap(),
        previous: ImageVersion::try_new(42),
    };
    assert_eq!(
        RecoveryEvent::parse_verified_short_frame(&req),
        Some(RecoveryEvent::Request(header))
    );

    let mut bad_page_req = req;
    bad_page_req[8] = 32;
    assert!(seal_short_frame(&mut bad_page_req));
    assert_eq!(
        RecoveryEvent::parse_verified_short_frame(&bad_page_req),
        Some(RecoveryEvent::InvalidRequest(RawHeader {
            slot: 1,
            page: 32,
            version: 42,
        }))
    );

    let mut confirm = [0_u8; CONFIRM_LEN];
    confirm[2..7].copy_from_slice(&FRAME_PREFIX);
    confirm[7] = 0;
    confirm[8] = DONE_PAGE_INDEX;
    confirm[9..13].copy_from_slice(&99_u32.to_le_bytes());
    assert!(seal_short_frame(&mut confirm));
    assert_eq!(
        RecoveryEvent::parse_verified_short_frame(&confirm),
        Some(RecoveryEvent::Confirm(Confirmation {
            slot: SlotId::A,
            version: ImageVersion::try_new(99).unwrap(),
        }))
    );

    // Wrong prefix or length is ignored.
    let mut bad_prefix = req;
    bad_prefix[6] = 0xfe;
    assert_eq!(RecoveryEvent::parse_verified_short_frame(&bad_prefix), None);
    assert_eq!(RecoveryEvent::parse_verified_short_frame(&req[..10]), None);

    // Encode response using shared lcm-protocol encoder and verify CRC + zeroed tag region.
    let page = [0x5a_u8; PAGE_SIZE];
    let mut out = [0xff_u8; RESPONSE_LEN];
    encode_loader_response_into(header, &page, &mut out);
    assert_eq!(out[0], vesc_protocol::SHORT_FRAME_START);
    assert_eq!(out[1], u8::try_from(RESPONSE_LEN - 5).unwrap());
    assert_eq!(&out[2..13], &req[2..13]);
    assert_eq!(&out[13..141], &page);
    assert_eq!(&out[141..173], &[0_u8; 32]);
    assert_eq!(
        u16::from_be_bytes([out[173], out[174]]),
        lcm_protocol::crc(&out[2..173])
    );
    assert_eq!(out[175], vesc_protocol::SHORT_FRAME_END);
}

#[test]
fn enum_wire_codes_match_protocol() {
    assert_eq!(u8::from(UartStatus::NotStarted), 0);
    assert_eq!(u8::from(UartStatus::Ready), 1);
    assert_eq!(u8::from(UartStatus::Unavailable), 2);
    assert_eq!(u8::from(UartStatus::Busy), 3);
    assert_eq!(u8::from(UartStatus::Rejected), 4);

    assert_eq!(u8::from(OtaState::Idle), 0);
    assert_eq!(u8::from(OtaState::Loading), 1);
    assert_eq!(u8::from(OtaState::Armed), 2);
    assert_eq!(u8::from(OtaState::Sending), 3);
    assert_eq!(u8::from(OtaState::Done), 4);
    assert_eq!(u8::from(OtaState::Error), 5);

    assert!(!OtaState::Idle.is_active());
    assert!(!OtaState::Loading.is_active());
    assert!(OtaState::Armed.is_active());
    assert!(OtaState::Sending.is_active());
    assert!(!OtaState::Done.is_active());
    assert!(!OtaState::Error.is_active());
}
