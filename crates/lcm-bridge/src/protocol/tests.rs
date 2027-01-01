use super::*;
use lcm_protocol::PAGE_SIZE;

#[test]
fn encode_ack_and_status_enforces_bounds_without_panicking() {
    let mut ack = [0xa5_u8; ACK_LEN];
    assert_eq!(encode_ack(&mut ack, CMD_UPDATE_RESET, 0), ACK_LEN);
    assert_eq!(ack, [CMD_UPDATE_RESET, 0]);

    let status = StatusSnapshot {
        uart_status: UartStatus::Ready,
        rx_bytes: 0x0102_0304,
        tx_bytes: 0x0506_0708,
        rx_frames: 0x090a_0b0c,
        last_frame: &[0x02, 0x01, 0xaa, 0xbb, 0xcc, 0x03],
        last_frame_len: 6,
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

    assert_eq!(
        UartStatus::from_error(UartError::Unavailable),
        UartStatus::Unavailable
    );
    assert_eq!(UartStatus::from_error(UartError::Busy), UartStatus::Busy);
    assert_eq!(
        UartStatus::from_error(UartError::Rejected),
        UartStatus::Rejected
    );
    assert_eq!(
        UartStatus::from_error(UartError::BufferTooLong),
        UartStatus::Rejected
    );
    assert_eq!(
        UartStatus::from_error(UartError::InvalidRead),
        UartStatus::Rejected
    );
}

#[test]
fn update_begin_and_arm_replays_ack_only_for_the_same_image() {
    let version = lcm_protocol::update::ImageVersion::try_new(9).unwrap();
    let image = crate::support::valid_image(version.get(), 0x5a);
    let crc = lcm_protocol::crc(&image);
    let [v0, v1, v2, v3] = version.get().to_le_bytes();
    let [c0, c1] = crc.to_be_bytes();
    let begin = [CMD_UPDATE_BEGIN, v0, v1, v2, v3, c0, c1];
    let mut state = BridgeState::new();
    let mut reply = [0_u8; MAX_REPLY_LEN];

    let len = handle_command(&mut state, &begin, &mut reply).unwrap();
    assert_eq!(&reply[..len], &[CMD_UPDATE_BEGIN, 0]);
    let len = handle_command(&mut state, &begin, &mut reply).unwrap();
    assert_eq!(&reply[..len], &[CMD_UPDATE_BEGIN, 0]);

    for raw in 0..lcm_protocol::update::APP_PAGES_U8 {
        let start = usize::from(raw) * PAGE_SIZE;
        let mut command = [0; 2 + PAGE_SIZE];
        command[0] = CMD_UPDATE_PAGE;
        command[1] = raw;
        command[2..].copy_from_slice(&image[start..start + PAGE_SIZE]);
        let len = handle_command(&mut state, &command, &mut reply).unwrap();
        assert_eq!(&reply[..len], &[CMD_UPDATE_PAGE, raw]);
    }
    let arm = [CMD_UPDATE_ARM, c0, c1];
    let len = handle_command(&mut state, &arm, &mut reply).unwrap();
    assert_eq!(&reply[..len], &[CMD_UPDATE_ARM, 0]);
    let len = handle_command(&mut state, &arm, &mut reply).unwrap();
    assert_eq!(&reply[..len], &[CMD_UPDATE_ARM, 0]);

    let stale = [CMD_UPDATE_BEGIN, v0, v1, v2, v3, c0 ^ 1, c1];
    let len = handle_command(&mut state, &stale, &mut reply).unwrap();
    assert_eq!(&reply[..len], &[CMD_UPDATE_BEGIN, 1]);
}

#[cfg(not(target_arch = "arm"))]
mod properties;
