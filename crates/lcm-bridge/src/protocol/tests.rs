use super::*;
use lcm_protocol::PAGE_SIZE;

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
    for cmd in [0x10, 0x11, 0x12, 0x13, 0x20, 0x21, 0x22, 0x23, 0x24] {
        assert_eq!(Command::parse(&[cmd]), None);
    }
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
