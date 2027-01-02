use super::*;
use proptest::prelude::*;

proptest! {
    #[test]
    fn bridge_status_roundtrips_all_valid_states_and_rejects_invalid(
        state_id in 0u8..=5,
        pages_sent in any::<u8>(),
        req_page in any::<u8>(),
        req_version in any::<u32>(),
        confirm_version in any::<u32>(),
    ) {
        let mut reply = [0u8; 12];
        reply[0] = CMD_UPDATE_STATUS;
        reply[1] = state_id;
        reply[2] = pages_sent;
        reply[3] = req_page;
        reply[4..8].copy_from_slice(&req_version.to_le_bytes());
        reply[8..12].copy_from_slice(&confirm_version.to_le_bytes());

        let parsed = BridgeStatus::parse(&reply).unwrap();
        prop_assert_eq!(parsed.state, BridgeOtaState::from_wire_id(state_id).unwrap());
        prop_assert_eq!(parsed.pages_sent, pages_sent);
        prop_assert_eq!(parsed.req_page, req_page);
        prop_assert_eq!(parsed.req_version, req_version);
        prop_assert_eq!(parsed.confirm_version, confirm_version);
    }

    #[test]
    fn bridge_status_rejects_wrong_opcode_state_or_length(
        bad_opcode in any::<u8>().prop_filter("not status opcode", |&b| b != CMD_UPDATE_STATUS),
        bad_state in 6u8..=u8::MAX,
        bad_len in prop_oneof![0usize..12, 13usize..=32],
        payload in proptest::collection::vec(any::<u8>(), 0..=32),
    ) {
        let mut valid = [CMD_UPDATE_STATUS, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        valid[0] = bad_opcode;
        prop_assert_eq!(
            BridgeStatus::parse(&valid).unwrap_err().to_string(),
            format!("unexpected CMD_UPDATE_STATUS reply: {valid:02x?}")
        );

        let mut invalid_state = [CMD_UPDATE_STATUS, bad_state, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        invalid_state[1] = bad_state;
        prop_assert_eq!(
            BridgeStatus::parse(&invalid_state).unwrap_err().to_string(),
            format!("unknown bridge update state {bad_state}")
        );

        let mut wrong_len = payload;
        wrong_len.resize(bad_len, 0);
        if !wrong_len.is_empty() {
            wrong_len[0] = CMD_UPDATE_STATUS;
        }
        prop_assert_eq!(
            BridgeStatus::parse(&wrong_len).unwrap_err().to_string(),
            format!("unexpected CMD_UPDATE_STATUS reply: {wrong_len:02x?}")
        );
    }

    #[test]
    fn update_arm_command_matches_crc16_big_endian(
        fill in any::<u8>(),
        patches in proptest::collection::vec((0usize..APP_SLOT_SIZE, any::<u8>()), 0..=64),
    ) {
        let mut image = [fill; APP_SLOT_SIZE];
        for (idx, byte) in patches {
            image[idx] = byte;
        }
        let cmd = update_arm_command(&image);
        let [hi, lo] = lcm_protocol::crc(&image).to_be_bytes();
        prop_assert_eq!(cmd, [CMD_UPDATE_ARM, hi, lo]);
    }

    #[test]
    fn update_page_command_roundtrips_valid_pages(
        page_idx in 0u8..update::APP_PAGES_U8,
        data in proptest::array::uniform::<_, PAGE_SIZE>(any::<u8>()),
    ) {
        let page = update::PageIndex::try_new(page_idx).unwrap();
        let cmd = update_page_command(page, &data);
        prop_assert_eq!(cmd[0], CMD_UPDATE_PAGE);
        prop_assert_eq!(cmd[1], page_idx);
        prop_assert_eq!(&cmd[2..], data.as_slice());
    }

    #[test]
    fn monitor_completes_only_on_expected_version_and_all_pages(
        expected in 1u32..=u32::MAX,
        confirm_version in prop_oneof![any::<u32>(), Just(0u32)],
        matching in any::<bool>(),
        pages_sent in prop_oneof![any::<u8>(), Just(update::APP_PAGES_U8)],
        elapsed_ms in 0u64..=90_000,
    ) {
        let confirm_version = if matching { expected } else { confirm_version };
        let mut monitor = UpdateMonitor::new(ImageVersion::try_new(expected).unwrap(), true);
        let done = BridgeStatus(UpdateStatus {
            state: BridgeOtaState::Done,
            pages_sent,
            req_page: 0xff,
            req_version: 0,
            confirm_version,
        });
        let action = monitor.observe(done, Duration::from_millis(elapsed_ms));
        prop_assert_eq!(
            action == MonitorAction::Complete,
            confirm_version == expected && pages_sent >= update::APP_PAGES_U8
        );
    }

    #[test]
    fn classify_ack_reply_matches_opcode_prefix(
        expected in any::<u8>(),
        status in any::<u8>(),
        reply in proptest::collection::vec(any::<u8>(), 0..=64),
    ) {
        let expected_frame = [expected, status];
        let actual = classify_ack_reply(expected, expected_frame, &reply);
        if reply.first().copied() != Some(expected) {
            prop_assert_eq!(actual, AppDataReply::Ignore);
        } else if reply.as_slice() == expected_frame {
            prop_assert_eq!(actual, AppDataReply::Match(Ok(())));
        } else {
            let AppDataReply::Match(Err(mismatch)) = actual else {
                prop_assert!(false, "matching opcode should retain rejected ACK bytes");
                return Ok(());
            };
            prop_assert_eq!(mismatch.as_slice(), reply.as_slice());
        }
    }
}
