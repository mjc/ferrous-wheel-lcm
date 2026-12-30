use super::*;
use vescpkg_rs::pin_init::PtrPinWith;

#[test]
fn init_in_place_matches_new() {
    let pinned = std::boxed::Box::pin_with(BridgeState::init_in_place()).unwrap();
    let fresh = BridgeState::new();
    assert_eq!(pinned.status_snapshot(), fresh.status_snapshot());
    assert_eq!(pinned.update_snapshot(), fresh.update_snapshot());
}

#[test]
fn armed_update_request_returns_a_144_byte_recovery_action() {
    let mut state = BridgeState::new();
    let mut body = [0x5a_u8; 256];
    body[..4].copy_from_slice(&0x2000_0800_u32.to_le_bytes());
    body[4..8].copy_from_slice(&(lcm_protocol::update::APP_BASE + 201).to_le_bytes());
    body[192..200].copy_from_slice(lcm_protocol::update::APP_MARKER);
    let image = lcm_protocol::update::package_app(
        lcm_protocol::update::ImageVersion::try_new(9).unwrap(),
        &body,
    )
    .unwrap();
    state.update_begin();
    for page in 0..lcm_protocol::update::APP_PAGES_U8 {
        let index = lcm_protocol::update::PageIndex::try_new(page).unwrap();
        let start = usize::from(page) * lcm_protocol::PAGE_SIZE;
        let bytes = <&[u8; lcm_protocol::PAGE_SIZE]>::try_from(
            &image[start..start + lcm_protocol::PAGE_SIZE],
        )
        .unwrap();
        assert_eq!(
            state.update_write_page(index, bytes),
            PageStatus::Accepted(index)
        );
    }
    assert_eq!(state.update_arm(lcm_protocol::crc(&image)), Ok(()));

    let mut request = [0_u8; lcm_protocol::update::REQUEST_LEN];
    request[1] = 11;
    request[2..7].copy_from_slice(&lcm_protocol::update::FRAME_PREFIX);
    request[8] = 7;
    request[9..13].copy_from_slice(&5_u32.to_le_bytes());
    assert!(vesc_protocol::seal_short_frame(&mut request));
    assert!(vesc_protocol::parse_short_frame(&request).is_some());
    assert!(
        lcm_protocol::update::decode_request_payload(
            vesc_protocol::parse_short_frame(&request).unwrap()
        )
        .is_some()
    );
    assert!(state.update.is_armed());
    let mut output = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    let action = state.process_rx_until_action(&request, &mut offset, &mut output);
    let TxAction::SendPage { generation, page } = action else {
        panic!("expected bootloader recovery action");
    };
    assert_eq!(output[1], 139);
    assert_eq!(
        &output[13..141],
        &image[7 * lcm_protocol::PAGE_SIZE..8 * lcm_protocol::PAGE_SIZE]
    );
    // A partial UART write must not advance pages_sent.
    state.record_update_sent(generation, page, 12);
    assert_eq!(state.update_snapshot().pages_sent, 0);
    state.record_update_sent(generation, page, lcm_protocol::update::RESPONSE_LEN);
    assert_eq!(state.update_snapshot().pages_sent, 1);
    assert!(state.is_ota_active());
}

#[cfg(not(target_arch = "arm"))]
mod properties;
