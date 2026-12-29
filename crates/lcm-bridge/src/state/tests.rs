use super::*;
use vescpkg_rs::pin_init::PtrPinWith;

#[test]
fn bench_reboot_waits_for_app_poll_even_when_ota_armed() {
    use lcm_protocol::recovery::{BENCH_REBOOT_FRAME, PAGE_SIZE, PAGES_PER_SLOT, SLOT_SIZE};
    let mut state = BridgeState::new();
    let mut reply = [0_u8; crate::MAX_REPLY_LEN];
    let image = [0x55_u8; SLOT_SIZE];
    let mut begin = [0_u8; 6];
    begin[0] = crate::protocol::CMD_OTA_BEGIN;
    begin[1] = 0;
    begin[2..6].copy_from_slice(&9_u32.to_le_bytes());
    assert_eq!(
        crate::handle_command(&mut state, &begin, &mut reply),
        Some(2)
    );
    for page in 0..PAGES_PER_SLOT {
        let mut pkt = [0_u8; 2 + PAGE_SIZE];
        pkt[0] = crate::protocol::CMD_OTA_PAGE;
        pkt[1] = u8::try_from(page).unwrap();
        pkt[2..].copy_from_slice(&image[page * PAGE_SIZE..(page + 1) * PAGE_SIZE]);
        assert_eq!(crate::handle_command(&mut state, &pkt, &mut reply), Some(2));
    }
    let crc = lcm_protocol::crc(&image).to_be_bytes();
    assert_eq!(
        crate::handle_command(
            &mut state,
            &[crate::protocol::CMD_OTA_ARM, crc[0], crc[1]],
            &mut reply
        ),
        Some(2)
    );
    assert!(state.is_ota_active());
    assert_eq!(state.queue_tx(&BENCH_REBOOT_FRAME), Some(10));
    let mut tx = [0_u8; RESPONSE_LEN];
    // Held until the next CRC-checked app poll.
    assert!(matches!(
        state.take_pending_tx_action(&mut tx),
        TxAction::None
    ));
    let poll = [2_u8, 1, 4, 0x40, 0x84, 3];
    let mut offset = 0;
    assert!(matches!(
        state.process_rx_until_action(&poll, &mut offset, SystemInstant::from_ticks(1), &mut tx),
        TxAction::Raw { len } if len.get() == 10
    ));
    assert_eq!(&tx[..10], &BENCH_REBOOT_FRAME);
    // Subsequent poll sees nothing left in pending_tx.
    let mut offset = 0;
    assert!(matches!(
        state.process_rx_until_action(&poll, &mut offset, SystemInstant::from_ticks(2), &mut tx),
        TxAction::None
    ));
}

#[test]
fn queue_tx_enforces_capacity_and_single_slot_busy_guard() {
    let mut state = BridgeState::new();
    assert_eq!(state.queue_tx(&[]), None);
    assert_eq!(state.queue_tx(&[0_u8; MAX_TX_CHUNK + 1]), None);

    assert_eq!(state.queue_tx(&[1, 2, 3]), Some(3));
    assert_eq!(state.queue_tx(&[4]), None);

    let mut out = [0_u8; MAX_TX_CHUNK];
    assert_eq!(state.take_pending_tx(&mut out), 3);
    assert_eq!(&out[..3], &[1, 2, 3]);
    assert_eq!(state.take_pending_tx(&mut out), 0);

    assert_eq!(state.queue_tx(&[4]), Some(1));
}

#[test]
fn reset_stats_preserves_uart_status_and_clears_buffers() {
    let mut state = BridgeState::new();
    state.set_uart_status(UartStatus::Ready);
    let mut ota_reply = [0_u8; RESPONSE_LEN];
    assert!(!state.push_rx_byte(0xaa, &mut ota_reply));
    state.record_tx_bytes(12);
    assert_eq!(state.queue_tx(&[0x01, 0x02]), Some(2));

    state.reset_stats();
    let snap = state.status_snapshot();
    assert_eq!(snap.uart_status, UartStatus::Ready);
    assert_eq!(snap.rx_bytes, 0);
    assert_eq!(snap.tx_bytes, 0);
    assert_eq!(snap.rx_frames, 0);
    assert_eq!(snap.last_frame, []);

    let mut drained = [0_u8; 8];
    assert_eq!(state.drain_rx(&mut drained), 0);
    let mut tx = [0_u8; MAX_TX_CHUNK];
    assert_eq!(state.take_pending_tx(&mut tx), 0);
}

#[test]
fn init_in_place_matches_new() {
    let pinned = std::boxed::Box::pin_with(BridgeState::init_in_place()).unwrap();
    let fresh = BridgeState::new();
    assert_eq!(pinned.status_snapshot(), fresh.status_snapshot());
    assert_eq!(pinned.stage0_snapshot(), fresh.stage0_snapshot());
    assert_eq!(pinned.ota().snapshot(), fresh.ota().snapshot());
}

#[test]
fn armed_stage0_request_returns_a_144_byte_recovery_action() {
    let mut state = BridgeState::new();
    let mut body = [0x5a_u8; 256];
    body[..4].copy_from_slice(&0x2000_0800_u32.to_le_bytes());
    body[4..8].copy_from_slice(&(lcm_protocol::stage0::APP_BASE + 201).to_le_bytes());
    body[192..200].copy_from_slice(lcm_protocol::stage0::STAGE1_APP_MARKER);
    let image = lcm_protocol::stage0::package_stage0_app(
        lcm_protocol::stage0::ImageVersion::try_new(9).unwrap(),
        &body,
    )
    .unwrap();
    state.stage0_begin();
    for page in 0..lcm_protocol::stage0::APP_PAGES_U8 {
        let index = lcm_protocol::stage0::Stage0PageIndex::try_new(page).unwrap();
        let start = usize::from(page) * lcm_protocol::recovery::PAGE_SIZE;
        let bytes = <&[u8; lcm_protocol::recovery::PAGE_SIZE]>::try_from(
            &image[start..start + lcm_protocol::recovery::PAGE_SIZE],
        )
        .unwrap();
        assert_eq!(
            state.stage0_write_page(index, bytes),
            Stage0PageStatus::Accepted(index)
        );
    }
    assert_eq!(
        state.stage0_arm(
            lcm_protocol::stage0::crc32_ieee(&image),
            lcm_protocol::crc(&image),
        ),
        Ok(())
    );

    let mut request = [0_u8; lcm_protocol::stage0::REQUEST_LEN];
    request[1] = 11;
    request[2..7].copy_from_slice(&lcm_protocol::stage0::FRAME_PREFIX);
    request[8] = 7;
    request[9..13].copy_from_slice(&5_u32.to_le_bytes());
    assert!(vesc_protocol::seal_short_frame(&mut request));
    assert!(vesc_protocol::parse_short_frame(&request).is_some());
    assert!(
        lcm_protocol::stage0::decode_request_payload(
            vesc_protocol::parse_short_frame(&request).unwrap()
        )
        .is_some()
    );
    assert!(state.stage0.is_armed());
    let mut output = [0_u8; RESPONSE_LEN];
    let mut offset = 0;
    let action = state.process_rx_until_action(
        &request,
        &mut offset,
        SystemInstant::from_ticks(1),
        &mut output,
    );
    let TxAction::Stage0Recovery { generation, page } = action else {
        panic!("expected Stage 0 recovery action");
    };
    assert_eq!(output[1], 139);
    assert_eq!(
        &output[13..141],
        &image[7 * lcm_protocol::recovery::PAGE_SIZE..8 * lcm_protocol::recovery::PAGE_SIZE]
    );
    // A partial UART write must not advance pages_sent.
    state.record_stage0_sent(generation, page, 12);
    assert_eq!(state.stage0_snapshot().pages_sent, 0);
    state.record_stage0_sent(generation, page, lcm_protocol::stage0::RESPONSE_LEN);
    assert_eq!(state.stage0_snapshot().pages_sent, 1);
    assert!(state.is_ota_active());
}

#[test]
fn processes_two_recovery_requests_in_one_64_byte_chunk_and_defers_accounting() {
    use crate::protocol::{CMD_OTA_ARM, CMD_OTA_BEGIN, CMD_OTA_PAGE};
    use lcm_protocol::recovery::PAGES_PER_SLOT;
    use lcm_protocol::recovery::{FRAME_PREFIX, PAGE_SIZE, REQUEST_LEN, SLOT_SIZE};
    use vesc_protocol::seal_short_frame;

    let mut state = BridgeState::new();
    let mut reply = [0_u8; 2 + PAGE_SIZE];
    let mut image = [0_u8; SLOT_SIZE];
    for (idx, byte) in image.iter_mut().enumerate() {
        *byte = u8::try_from(idx / PAGE_SIZE).unwrap();
    }

    // Load and arm slot 1 version 7.
    let mut begin = [0_u8; 6];
    begin[0] = CMD_OTA_BEGIN;
    begin[1] = 1;
    begin[2..6].copy_from_slice(&7_u32.to_le_bytes());
    assert_eq!(
        crate::handle_command(&mut state, &begin, &mut reply),
        Some(2)
    );
    for page in 0..PAGES_PER_SLOT {
        let mut pkt = [0_u8; 2 + PAGE_SIZE];
        pkt[0] = CMD_OTA_PAGE;
        pkt[1] = u8::try_from(page).unwrap();
        pkt[2..].copy_from_slice(&image[page * PAGE_SIZE..(page + 1) * PAGE_SIZE]);
        assert_eq!(crate::handle_command(&mut state, &pkt, &mut reply), Some(2));
    }
    let crc = lcm_protocol::crc(&image).to_be_bytes();
    assert_eq!(
        crate::handle_command(&mut state, &[CMD_OTA_ARM, crc[0], crc[1]], &mut reply),
        Some(2)
    );

    // Pack two complete 16-byte recovery requests into one 64-byte chunk.
    let mut chunk = [0xee_u8; 64];
    let make_req = |page: u8| {
        let mut req = [0_u8; REQUEST_LEN];
        req[2..7].copy_from_slice(&FRAME_PREFIX);
        req[7] = 1;
        req[8] = page;
        req[9..13].copy_from_slice(&6_u32.to_le_bytes());
        assert!(seal_short_frame(&mut req));
        req
    };
    let req1 = make_req(31);
    let req2 = make_req(0);
    chunk[..REQUEST_LEN].copy_from_slice(&req1);
    chunk[REQUEST_LEN..2 * REQUEST_LEN].copy_from_slice(&req2);

    let mut offset = 0_usize;
    let mut tx_buf = [0xa5_u8; RESPONSE_LEN];

    // First request prepared at offset 16; counter not yet incremented.
    let action1 = state.process_rx_until_action(
        &chunk,
        &mut offset,
        SystemInstant::from_ticks(0),
        &mut tx_buf,
    );
    assert_eq!(offset, REQUEST_LEN);
    let TxAction::Recovery { generation: gen1 } = action1 else {
        panic!("expected recovery action 1, got {action1:?}");
    };
    assert_eq!(tx_buf[7], 1);
    assert_eq!(tx_buf[8], 31);
    assert_eq!(&tx_buf[9..13], &6_u32.to_le_bytes());
    assert_eq!(&tx_buf[13..141], &[31_u8; PAGE_SIZE]);
    assert_eq!(state.ota().snapshot().pages_sent, 0);
    assert_eq!(state.status_snapshot().tx_bytes, 0);

    // Simulate successful UART write for request 1.
    state.record_recovery_sent(gen1, RESPONSE_LEN);
    assert_eq!(state.ota().snapshot().state, crate::OtaState::Sending);
    assert_eq!(state.ota().snapshot().pages_sent, 1);
    assert_eq!(
        state.status_snapshot().tx_bytes,
        u32::try_from(RESPONSE_LEN).unwrap()
    );

    // Second request prepared at offset 32.
    let action2 = state.process_rx_until_action(
        &chunk,
        &mut offset,
        SystemInstant::from_ticks(0),
        &mut tx_buf,
    );
    assert_eq!(offset, 2 * REQUEST_LEN);
    let TxAction::Recovery { generation: gen2 } = action2 else {
        panic!("expected recovery action 2, got {action2:?}");
    };
    assert_eq!(tx_buf[7], 1);
    assert_eq!(tx_buf[8], 0);
    assert_eq!(&tx_buf[9..13], &6_u32.to_le_bytes());
    assert_eq!(&tx_buf[13..141], &[0_u8; PAGE_SIZE]);

    // Simulate FAILED UART write: do not call record_recovery_sent.
    assert_eq!(state.ota().snapshot().pages_sent, 1);
    assert_eq!(
        state.status_snapshot().tx_bytes,
        u32::try_from(RESPONSE_LEN).unwrap()
    );
    let _ = gen2;

    // Remaining bytes in chunk produce no action and preserve offset progression.
    let action3 = state.process_rx_until_action(
        &chunk,
        &mut offset,
        SystemInstant::from_ticks(0),
        &mut tx_buf,
    );
    assert_eq!(action3, TxAction::None);
    assert_eq!(offset, chunk.len());
}
