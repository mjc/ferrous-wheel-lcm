use super::*;
use vescpkg_rs::pin_init::PtrPinWith;

#[test]
fn bench_reboot_waits_for_app_poll() {
    use lcm_protocol::BENCH_REBOOT_FRAME;
    let mut state = BridgeState::new();
    assert_eq!(state.queue_tx(&BENCH_REBOOT_FRAME), Some(10));
    let mut tx = [0_u8; MAX_TX_CHUNK];
    // Held until the next CRC-checked app poll.
    assert!(matches!(
        state.take_pending_tx_action(&mut tx),
        TxAction::None
    ));
    let poll = [2_u8, 1, 4, 0x40, 0x84, 3];
    let mut offset = 0;
    assert!(matches!(
        state.process_rx_until_action(&poll, &mut offset, &mut tx),
        TxAction::Raw { len } if len.get() == 10
    ));
    assert_eq!(&tx[..10], &BENCH_REBOOT_FRAME);
    // Subsequent poll sees nothing left in pending_tx.
    let mut offset = 0;
    assert!(matches!(
        state.process_rx_until_action(&poll, &mut offset, &mut tx),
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
    let mut ota_reply = [0_u8; MAX_TX_CHUNK];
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
        let start = usize::from(page) * lcm_protocol::PAGE_SIZE;
        let bytes = <&[u8; lcm_protocol::PAGE_SIZE]>::try_from(
            &image[start..start + lcm_protocol::PAGE_SIZE],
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
    let mut output = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    let action = state.process_rx_until_action(&request, &mut offset, &mut output);
    let TxAction::Stage0Recovery { generation, page } = action else {
        panic!("expected Stage 0 recovery action");
    };
    assert_eq!(output[1], 139);
    assert_eq!(
        &output[13..141],
        &image[7 * lcm_protocol::PAGE_SIZE..8 * lcm_protocol::PAGE_SIZE]
    );
    // A partial UART write must not advance pages_sent.
    state.record_stage0_sent(generation, page, 12);
    assert_eq!(state.stage0_snapshot().pages_sent, 0);
    state.record_stage0_sent(generation, page, lcm_protocol::stage0::RESPONSE_LEN);
    assert_eq!(state.stage0_snapshot().pages_sent, 1);
    assert!(state.is_ota_active());
}
