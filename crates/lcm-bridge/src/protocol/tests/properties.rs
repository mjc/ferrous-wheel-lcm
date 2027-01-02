use super::*;
use lcm_protocol::settings::{SettingsSnapshot, SettingsStatus};
use proptest::collection::vec;
use proptest::prelude::*;

const KNOWN_OPCODES: [u8; 13] = [
    CMD_STATUS,
    CMD_HELLO,
    CMD_UPDATE_BEGIN,
    CMD_UPDATE_PAGE,
    CMD_UPDATE_ARM,
    CMD_UPDATE_STATUS,
    CMD_UPDATE_ENTER_OTA,
    CMD_UPDATE_RESET,
    CMD_UPDATE_EMBEDDED,
    CMD_SETTINGS_GET,
    CMD_SETTINGS_SET,
    CMD_SETTINGS_POLL,
    CMD_SETTINGS_CANCEL,
];

fn zero_arg_command() -> impl Strategy<Value = (u8, Command<'static>)> {
    prop_oneof![
        Just((CMD_STATUS, Command::Status)),
        Just((
            CMD_HELLO,
            Command::Hello {
                auto_read_settings: false,
            },
        )),
        Just((CMD_UPDATE_BEGIN, Command::Update(UpdateCommand::Begin))),
        Just((CMD_UPDATE_STATUS, Command::Update(UpdateCommand::Status))),
        Just((
            CMD_UPDATE_ENTER_OTA,
            Command::Update(UpdateCommand::EnterOta),
        )),
        Just((CMD_UPDATE_RESET, Command::Update(UpdateCommand::Reset))),
        Just((
            CMD_UPDATE_EMBEDDED,
            Command::Update(UpdateCommand::EmbeddedInfo),
        )),
        Just((CMD_SETTINGS_GET, Command::Settings(SettingsCommand::Get))),
        Just((CMD_SETTINGS_POLL, Command::Settings(SettingsCommand::Poll))),
        Just((
            CMD_SETTINGS_CANCEL,
            Command::Settings(SettingsCommand::Cancel),
        )),
    ]
}

fn frame_kind_strategy() -> impl Strategy<Value = FrameKind> {
    prop_oneof![
        Just(FrameKind::None),
        Just(FrameKind::App),
        Just(FrameKind::Loader),
    ]
}

fn uart_status_strategy() -> impl Strategy<Value = UartStatus> {
    prop_oneof![
        Just(UartStatus::NotStarted),
        Just(UartStatus::Ready),
        Just(UartStatus::Unavailable),
        Just(UartStatus::Busy),
        Just(UartStatus::Rejected),
    ]
}

fn ota_state_strategy() -> impl Strategy<Value = OtaState> {
    prop_oneof![
        Just(OtaState::Idle),
        Just(OtaState::Loading),
        Just(OtaState::Armed),
        Just(OtaState::Sending),
        Just(OtaState::Done),
        Just(OtaState::Error),
    ]
}

fn settings_status_strategy() -> impl Strategy<Value = SettingsStatus> {
    prop_oneof![
        Just(SettingsStatus::Ok),
        Just(SettingsStatus::NotStationary),
        Just(SettingsStatus::StaleTelemetry),
        Just(SettingsStatus::Locked),
        Just(SettingsStatus::PadsActive),
        Just(SettingsStatus::MenuActive),
        Just(SettingsStatus::FaultActive),
        Just(SettingsStatus::InvalidValue),
        Just(SettingsStatus::SaveFailed),
    ]
}

fn settings_snapshot_strategy() -> impl Strategy<Value = SettingsSnapshot> {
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
            )| {
                SettingsSnapshot::try_new(lcm_protocol::settings::SettingsSnapshotFields {
                    guard_flags,
                    pref_flags,
                    headlight_preset,
                    headlight_brightness,
                    idle_effect,
                    ride_effect,
                    duty_alert_pct,
                    personal_color_hue,
                })
                .unwrap_or_default()
            },
        )
}

proptest! {
    #[test]
    fn zero_arg_commands_parse_exact_and_reject_trailing_bytes(
        (opcode, expected) in zero_arg_command(),
        tail in vec(any::<u8>(), 1..32),
    ) {
        let single = [opcode];
        prop_assert_eq!(Command::parse(&single), Some(expected));
        let mut extended = std::vec![opcode];
        extended.extend_from_slice(&tail);
        // CMD_UPDATE_EMBEDDED uniquely accepts [0x36, 0x01]; CMD_HELLO accepts [0x02, 0x01].
        if opcode == CMD_UPDATE_EMBEDDED && tail.as_slice() == [EMBEDDED_ACTION_ARM] {
            prop_assert_eq!(
                Command::parse(&extended),
                Some(Command::Update(UpdateCommand::ArmEmbedded))
            );
        } else if opcode == CMD_HELLO && tail.as_slice() == [HELLO_ACTION_AUTO_SETTINGS] {
            prop_assert_eq!(
                Command::parse(&extended),
                Some(Command::Hello {
                    auto_read_settings: true,
                })
            );
        } else {
            prop_assert_eq!(Command::parse(&extended), None);
        }
    }

    #[test]
    fn unknown_opcodes_are_always_rejected(
        opcode in any::<u8>().prop_filter("must be unknown", |b| !KNOWN_OPCODES.contains(b)),
        tail in vec(any::<u8>(), 0..140),
    ) {
        prop_assert_eq!(Command::parse(&[]), None);
        let mut packet = std::vec::Vec::with_capacity(1 + tail.len());
        packet.push(opcode);
        packet.extend_from_slice(&tail);
        prop_assert_eq!(Command::parse(&packet), None);
    }

    #[test]
    fn update_page_parses_index_and_payload_length_precisely(
        page_byte in prop_oneof![
            Just(lcm_protocol::update::MANIFEST_PAGE_INDEX),
            Just(lcm_protocol::update::APP_PAGES_U8),
            any::<u8>()
        ],
        payload_len in prop_oneof![
            3 => Just(PAGE_SIZE),
            2 => Just(PAGE_SIZE - 1),
            2 => Just(PAGE_SIZE + 1),
            2 => 0..=160_usize,
        ],
        fill in any::<u8>(),
    ) {
        prop_assert_eq!(
            Command::parse(&[CMD_UPDATE_PAGE]),
            Some(Command::Update(UpdateCommand::Page(Err(
                PageStatus::InvalidLength
            ))))
        );
        let mut packet = std::vec::Vec::with_capacity(2 + payload_len);
        packet.push(CMD_UPDATE_PAGE);
        packet.push(page_byte);
        packet.resize(2 + payload_len, fill);

        let parsed = Command::parse(&packet);
        let expected_page = lcm_protocol::update::PageIndex::try_new(page_byte);
        let expected_data = if payload_len == PAGE_SIZE {
            Some(&packet[2..])
        } else {
            None
        };
        match parsed {
            Some(Command::Update(UpdateCommand::Page(Ok((page, data))))) => {
                prop_assert_eq!(Some(page), expected_page);
                prop_assert_eq!(Some(data.as_slice()), expected_data);
            }
            Some(Command::Update(UpdateCommand::Page(Err(PageStatus::InvalidLength)))) => {
                prop_assert_eq!(expected_data, None);
            }
            Some(Command::Update(UpdateCommand::Page(Err(PageStatus::Rejected)))) => {
                prop_assert!(expected_data.is_some());
                prop_assert_eq!(expected_page, None);
            }
            other => prop_assert!(false, "unexpected parse result: {other:?}"),
        }

        let status = match (expected_page, expected_data) {
            (_, None) => PageStatus::InvalidLength,
            (None, Some(_)) => PageStatus::Rejected,
            (Some(page), Some(_)) => PageStatus::Accepted(page),
        };
        let expected_byte = match (expected_page, expected_data) {
            (_, None) => 0xfe,
            (None, Some(_)) => 0xff,
            (Some(page), Some(_)) => page.as_u8(),
        };
        prop_assert_eq!(status.as_u8(), expected_byte);
    }

    #[test]
    fn update_arm_decodes_big_endian_crc_and_rejects_other_lengths(
        crc16 in any::<u16>(),
        tail in vec(any::<u8>(), 0..16),
    ) {
        let [hi, lo] = crc16.to_be_bytes();
        let valid = [CMD_UPDATE_ARM, hi, lo];
        prop_assert_eq!(
            Command::parse(&valid),
            Some(Command::Update(UpdateCommand::Arm { crc16 }))
        );
        if tail.len() != 2 {
            let mut bad = std::vec![CMD_UPDATE_ARM];
            bad.extend_from_slice(&tail);
            prop_assert_eq!(Command::parse(&bad), None);
        }
    }

    #[test]
    fn update_embedded_accepts_only_query_or_arm_action(
        tail in prop_oneof![Just(std::vec![]), Just(std::vec![1]), vec(any::<u8>(), 1..16)],
    ) {
        let mut packet = std::vec![CMD_UPDATE_EMBEDDED];
        packet.extend_from_slice(&tail);
        let expected = match tail.as_slice() {
            [] => Some(Command::Update(UpdateCommand::EmbeddedInfo)),
            [EMBEDDED_ACTION_ARM] => Some(Command::Update(UpdateCommand::ArmEmbedded)),
            _ => None,
        };
        prop_assert_eq!(Command::parse(&packet), expected);
    }

    #[test]
    fn settings_set_parses_raw_pair_and_rejects_wrong_length(
        op in any::<u8>(),
        value in any::<u8>(),
        tail in vec(any::<u8>(), 0..16),
    ) {
        let valid = [CMD_SETTINGS_SET, op, value];
        prop_assert_eq!(
            Command::parse(&valid),
            Some(Command::Settings(SettingsCommand::Set { op, value }))
        );
        if tail.len() != 2 {
            let mut bad = std::vec![CMD_SETTINGS_SET];
            bad.extend_from_slice(&tail);
            prop_assert_eq!(Command::parse(&bad), None);
        }
    }

    #[test]
    fn arbitrary_packets_never_panic_and_respect_reply_bounds(
        packet in vec(any::<u8>(), 0..200),
        reply_len in 0..=(MAX_REPLY_LEN + 4),
    ) {
        let mut state = BridgeState::new();
        let mut reply = std::vec![0xa5_u8; reply_len];
        let written = handle_command(&mut state, &packet, &mut reply);
        if let Some(len) = written {
            prop_assert!(len <= reply_len);
            prop_assert!(reply[len..].iter().all(|&b| b == 0xa5));
            prop_assert_eq!(reply[0], packet[0]);
        } else {
            prop_assert!(reply.iter().all(|&b| b == 0xa5));
        }
    }

    #[test]
    fn encode_status_roundtrips_and_preflights_short_buffers(
        uart_status in uart_status_strategy(),
        rx_bytes in any::<u32>(),
        tx_bytes in any::<u32>(),
        rx_frames in any::<u32>(),
        last_frame in vec(any::<u8>(), 0..=MAX_CAPTURED_FRAME),
        buf_len in 0..=(MAX_REPLY_LEN + 4),
    ) {
        let snapshot = StatusSnapshot {
            uart_status,
            rx_bytes,
            tx_bytes,
            rx_frames,
            last_frame: &last_frame,
            last_frame_len: u8::try_from(last_frame.len()).unwrap(),
        };
        let needed = STATUS_HEADER_LEN + last_frame.len();
        let mut buf = std::vec![0xa5_u8; buf_len];
        if buf_len < needed {
            prop_assert_eq!(encode_status(&mut buf, &snapshot), None);
            prop_assert!(buf.iter().all(|&b| b == 0xa5));
        } else {
            prop_assert_eq!(encode_status(&mut buf, &snapshot), Some(needed));
            prop_assert_eq!(buf[0], CMD_STATUS);
            prop_assert_eq!(buf[1], uart_status.as_u8());
            prop_assert_eq!(u32::from_le_bytes(buf[2..6].try_into().unwrap()), rx_bytes);
            prop_assert_eq!(u32::from_le_bytes(buf[6..10].try_into().unwrap()), tx_bytes);
            prop_assert_eq!(u32::from_le_bytes(buf[10..14].try_into().unwrap()), rx_frames);
            prop_assert_eq!(usize::from(buf[14]), last_frame.len());
            prop_assert_eq!(&buf[15..needed], last_frame.as_slice());
            prop_assert!(buf[needed..].iter().all(|&b| b == 0xa5));
        }
    }

    #[test]
    fn encode_update_status_roundtrips_and_preflights(
        state in ota_state_strategy(),
        pages_sent in any::<u8>(),
        req_page in any::<u8>(),
        req_version in any::<u32>(),
        confirm_version in any::<u32>(),
        buf_len in 0..=20_usize,
    ) {
        let snapshot = UpdateSnapshot {
            state,
            pages_sent,
            req_page,
            req_version,
            confirm_version,
        };
        let mut buf = std::vec![0xa5_u8; buf_len];
        if buf_len < UPDATE_STATUS_REPLY_LEN {
            prop_assert_eq!(encode_update_status(&mut buf, snapshot), None);
            prop_assert!(buf.iter().all(|&b| b == 0xa5));
        } else {
            prop_assert_eq!(
                encode_update_status(&mut buf, snapshot),
                Some(UPDATE_STATUS_REPLY_LEN)
            );
            prop_assert_eq!(buf[0], CMD_UPDATE_STATUS);
            prop_assert_eq!(buf[1], state.as_u8());
            prop_assert_eq!(buf[2], pages_sent);
            prop_assert_eq!(buf[3], req_page);
            prop_assert_eq!(u32::from_le_bytes(buf[4..8].try_into().unwrap()), req_version);
            prop_assert_eq!(
                u32::from_le_bytes(buf[8..12].try_into().unwrap()),
                confirm_version
            );
            prop_assert_eq!(
                UpdateStatus::decode(&buf[..UPDATE_STATUS_REPLY_LEN]),
                Ok(UpdateStatus {
                    state,
                    pages_sent,
                    req_page,
                    req_version,
                    confirm_version,
                })
            );
            prop_assert!(buf[UPDATE_STATUS_REPLY_LEN..].iter().all(|&b| b == 0xa5));
        }
    }

    #[test]
    fn hello_accepts_only_query_or_auto_settings_action(
        tail in prop_oneof![Just(std::vec![]), Just(std::vec![1]), vec(any::<u8>(), 1..16)],
    ) {
        let mut packet = std::vec![CMD_HELLO];
        packet.extend_from_slice(&tail);
        let expected = match tail.as_slice() {
            [] => Some(Command::Hello {
                auto_read_settings: false,
            }),
            [HELLO_ACTION_AUTO_SETTINGS] => Some(Command::Hello {
                auto_read_settings: true,
            }),
            _ => None,
        };
        prop_assert_eq!(Command::parse(&packet), expected);
    }

    #[test]
    fn encode_hello_roundtrips_and_preflights(
        uart_status in uart_status_strategy(),
        rx_frames in any::<u32>(),
        rx_age_ms in any::<u16>(),
        frame_kind in frame_kind_strategy(),
        ota_state in ota_state_strategy(),
        embedded_version in proptest::option::of(any::<u32>()),
        settings_ack in any::<u8>(),
        settings_seq in any::<u8>(),
        settings_phase in any::<u8>(),
        buf_len in 0..=24_usize,
    ) {
        let snapshot = HelloSnapshot {
            uart_status,
            rx_frames,
            rx_age_ms,
            frame_kind,
            ota_state,
        };
        let mut buf = std::vec![0xa5_u8; buf_len];
        if buf_len < HELLO_LEN {
            prop_assert_eq!(
                encode_hello(
                    &mut buf,
                    snapshot,
                    embedded_version,
                    settings_ack,
                    settings_seq,
                    settings_phase
                ),
                None
            );
            prop_assert!(buf.iter().all(|&b| b == 0xa5));
        } else {
            prop_assert_eq!(
                encode_hello(
                    &mut buf,
                    snapshot,
                    embedded_version,
                    settings_ack,
                    settings_seq,
                    settings_phase
                ),
                Some(HELLO_LEN)
            );
            prop_assert_eq!(buf[0], CMD_HELLO);
            prop_assert_eq!(buf[1], uart_status.as_u8());
            prop_assert_eq!(u32::from_le_bytes(buf[2..6].try_into().unwrap()), rx_frames);
            prop_assert_eq!(u16::from_le_bytes(buf[6..8].try_into().unwrap()), rx_age_ms);
            prop_assert_eq!(buf[8], frame_kind.id());
            prop_assert_eq!(buf[9], u8::from(embedded_version.is_some()));
            prop_assert_eq!(
                u32::from_le_bytes(buf[10..14].try_into().unwrap()),
                embedded_version.unwrap_or(0)
            );
            prop_assert_eq!(buf[14], ota_state.as_u8());
            prop_assert_eq!(buf[15], settings_ack);
            prop_assert_eq!(buf[16], settings_seq);
            prop_assert_eq!(buf[17], settings_phase);
            prop_assert!(buf[HELLO_LEN..].iter().all(|&b| b == 0xa5));
        }
    }

    #[test]
    fn encode_embedded_info_roundtrips_and_preflights(
        version in proptest::option::of(any::<u32>()),
        buf_len in 0..=10_usize,
    ) {
        let mut buf = std::vec![0xa5_u8; buf_len];
        if buf_len < EMBEDDED_INFO_LEN {
            prop_assert_eq!(encode_embedded_info(&mut buf, version), None);
            prop_assert!(buf.iter().all(|&b| b == 0xa5));
        } else {
            prop_assert_eq!(encode_embedded_info(&mut buf, version), Some(EMBEDDED_INFO_LEN));
            prop_assert_eq!(buf[0], CMD_UPDATE_EMBEDDED);
            prop_assert_eq!(buf[1], u8::from(version.is_some()));
            prop_assert_eq!(
                u32::from_le_bytes(buf[2..6].try_into().unwrap()),
                version.unwrap_or(0)
            );
            prop_assert!(buf[EMBEDDED_INFO_LEN..].iter().all(|&b| b == 0xa5));
        }
    }

    #[test]
    fn encode_settings_poll_roundtrips_and_preflights(
        seq in any::<u8>(),
        op in any::<u8>(),
        has_snapshot in any::<bool>(),
        status in settings_status_strategy(),
        snapshot in settings_snapshot_strategy(),
        buf_len in 0..=20_usize,
    ) {
        let phase = BridgeState::new().settings_snapshot().phase;
        let poll = SettingsPollSnapshot {
            phase,
            seq,
            op,
            has_snapshot,
            status,
            snapshot: &snapshot,
        };
        let mut buf = std::vec![0xa5_u8; buf_len];
        if buf_len < SETTINGS_POLL_LEN {
            prop_assert_eq!(encode_settings_poll(&mut buf, poll), None);
            prop_assert!(buf.iter().all(|&b| b == 0xa5));
        } else {
            prop_assert_eq!(encode_settings_poll(&mut buf, poll), Some(SETTINGS_POLL_LEN));
            prop_assert_eq!(buf[0], CMD_SETTINGS_POLL);
            prop_assert_eq!(buf[1], phase.id());
            prop_assert_eq!(buf[2], seq);
            prop_assert_eq!(buf[3], op);
            prop_assert_eq!(buf[4], u8::from(has_snapshot));
            prop_assert_eq!(buf[5], status.id());
            prop_assert_eq!(buf[6], snapshot.guard_flags());
            prop_assert_eq!(buf[7], snapshot.pref_flags());
            prop_assert_eq!(buf[8], snapshot.headlight_preset());
            prop_assert_eq!(buf[9], snapshot.headlight_brightness());
            prop_assert_eq!(buf[10], snapshot.idle_effect());
            prop_assert_eq!(buf[11], snapshot.ride_effect());
            prop_assert_eq!(buf[12], snapshot.duty_alert_pct());
            prop_assert_eq!(buf[13], snapshot.personal_color_hue());
            prop_assert!(buf[SETTINGS_POLL_LEN..].iter().all(|&b| b == 0xa5));
        }
    }

    #[test]
    fn encode_settings_ack_writes_exact_tuple(
        cmd in any::<u8>(),
        status in any::<u8>(),
        seq in any::<u8>(),
    ) {
        let mut dst = [0xa5_u8; SETTINGS_ACK_LEN];
        prop_assert_eq!(encode_settings_ack(&mut dst, cmd, status, seq), SETTINGS_ACK_LEN);
        prop_assert_eq!(dst, [cmd, status, seq]);
    }

    #[test]
    fn uart_status_and_ota_state_wire_roundtrip(
        uart_status in uart_status_strategy(),
        ota_state in ota_state_strategy(),
    ) {
        prop_assert_eq!(UartStatus::from_wire_id(uart_status.as_u8()), Some(uart_status));
        prop_assert_eq!(OtaState::from_wire_id(ota_state.as_u8()), Some(ota_state));
        prop_assert_eq!(
            ota_state.is_active(),
            matches!(ota_state, OtaState::Armed | OtaState::Sending)
        );
    }
}
