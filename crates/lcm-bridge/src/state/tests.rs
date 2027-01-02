use super::*;
use crate::ui_session::UiUpdateError;
use vescpkg_rs::pin_init::PtrPinWith;

fn short_frame(payload: u8) -> [u8; 6] {
    let mut frame = [0_u8; 6];
    frame[0] = 0x02;
    frame[1] = 1;
    frame[2] = payload;
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
}

fn assert_status_frame(state: &mut BridgeState, expected: &[u8]) {
    let mut reply = [0_u8; crate::protocol::MAX_REPLY_LEN];
    let len =
        crate::protocol::handle_command(state, &[crate::protocol::CMD_STATUS], &mut reply).unwrap();
    assert_eq!(usize::from(reply[14]), expected.len());
    assert_eq!(&reply[15..len], expected);
}

fn feed(state: &mut BridgeState, bytes: &[u8], tx: &mut [u8; MAX_TX_CHUNK]) {
    for &byte in bytes {
        let _ = state.push_rx_byte(byte, tx);
    }
}

#[test]
fn loader_traffic_invalidates_idle_ui_settings() {
    let mut state = BridgeState::new();
    let token = state.ui.open(OtaState::Idle, false).token;
    let read = SettingsIntent::from_raw(SettingsIntentKind::Read, 0, 0).unwrap();
    assert!(state.ui.queue_settings(token, read, false, false).is_ok());
    assert_eq!(state.ui.settings_finished(true, false), None);
    let mut request = [0_u8; lcm_protocol::update::REQUEST_LEN];
    request[1] = 11;
    request[2..7].copy_from_slice(&lcm_protocol::update::FRAME_PREFIX);
    request[8] = 7;
    request[9..13].copy_from_slice(&5_u32.to_le_bytes());
    assert!(vesc_protocol::seal_short_frame(&mut request));
    feed(&mut state, &request, &mut [0; MAX_TX_CHUNK]);
    assert!(!state.ui.settings_loaded());
    assert!(!state.ui.settings_attempted());
}

#[test]
fn legacy_settings_cancel_does_not_wedge_the_ui_session() {
    let mut state = BridgeState::new();
    let token = state.ui_open().token;
    let read = SettingsIntent::from_raw(SettingsIntentKind::Read, 0, 0).unwrap();
    assert!(matches!(
        state.ui_queue_settings(token, read),
        Ok(SettingsRequest::Start(_))
    ));

    let mut reply = [0_u8; crate::protocol::MAX_REPLY_LEN];
    crate::protocol::handle_command(
        &mut state,
        &[crate::protocol::CMD_SETTINGS_CANCEL],
        &mut reply,
    )
    .unwrap();
    state.tick_ui(1);

    assert_eq!(state.ui.settings_current(), None);
    // The next request starts instead of queueing behind the cancelled one.
    assert!(matches!(
        state.ui_queue_settings(token, read),
        Ok(SettingsRequest::Start(_))
    ));
    assert!(state.is_settings_in_flight());
}

#[test]
fn ui_snapshot_encodes_rust_update_error_in_reserved_poll_flag_bits() {
    let mut state = BridgeState::new();
    let token = state.ui.open(OtaState::Idle, false).token;
    let version = lcm_protocol::update::ImageVersion::try_new(9).unwrap();
    assert_eq!(state.ui.embedded_armed(token, version), Ok(()));
    state
        .ui
        .advance(1, OtaState::Done, lcm_protocol::update::APP_PAGES_U8 - 1, 9);

    let Some(snapshot) = state.ui_snapshot(token) else {
        panic!("active UI session must return a snapshot");
    };
    assert_eq!(
        (snapshot.flags & 0xe0) >> 5,
        UiUpdateError::VersionMismatch.id()
    );
}

#[test]
fn idle_ui_session_hides_previous_terminal_update_state() {
    for state in [OtaState::Done, OtaState::Error] {
        let update = UpdateStatus {
            state,
            pages_sent: 112,
            req_page: 0,
            req_version: 2,
            confirm_version: 2,
        };
        assert_eq!(
            update_status_for_ui(update, UiUpdatePhase::Idle),
            UpdateStatus {
                state: OtaState::Idle,
                pages_sent: 0,
                ..update
            }
        );
        assert_eq!(update_status_for_ui(update, UiUpdatePhase::Error), update);
    }
    let active = UpdateStatus {
        state: OtaState::Sending,
        pages_sent: 42,
        req_page: 42,
        req_version: 2,
        confirm_version: 0,
    };
    assert_eq!(update_status_for_ui(active, UiUpdatePhase::Idle), active);
}

#[test]
fn init_in_place_matches_new() {
    let pinned = std::boxed::Box::pin_with(BridgeState::init_in_place()).unwrap();
    let fresh = BridgeState::new();
    assert_eq!(pinned.status_snapshot(), fresh.status_snapshot());
    assert_eq!(pinned.update_snapshot(), fresh.update_snapshot());
}

#[test]
fn loading_timeout_is_refreshed_by_an_accepted_page() {
    let mut state = BridgeState::new();
    state.update_begin();
    state.tick_ui(60_000);

    let page = lcm_protocol::update::PageIndex::try_new(0).unwrap();
    assert_eq!(
        state.update_write_page(page, &[0x5a; lcm_protocol::PAGE_SIZE]),
        PageStatus::Accepted(page)
    );
    state.tick_ui(60_000);
    assert_eq!(state.update_snapshot().state, OtaState::Loading);
    state.tick_ui(30_000);
    assert_eq!(state.update_snapshot().state, OtaState::Idle);
}

#[test]
fn ui_upload_expiry_is_reported_even_while_polls_renew_the_session() {
    let mut state = BridgeState::new();
    let token = state.ui_open().token;
    state.ui_begin_image(token, 19, 0x9d37).unwrap();
    assert_eq!(
        state.ui_accept_page(token, 0, &[0x5a; lcm_protocol::PAGE_SIZE]),
        Ok(PageDecision::Accepted)
    );

    for elapsed_seconds in 1..=90 {
        state.tick_ui(1_000);
        let snapshot = state
            .ui_snapshot(token)
            .expect("a poll renews the active UI session lease");
        if elapsed_seconds < 90 {
            assert_eq!(snapshot.update_phase, UiUpdatePhase::Uploading);
        } else {
            assert_eq!(snapshot.update_phase, UiUpdatePhase::Error);
            assert_eq!(
                (snapshot.flags & 0xe0) >> 5,
                UiUpdateError::Interrupted.id()
            );
        }
    }
    assert_eq!(state.update_snapshot().state, OtaState::Idle);

    state.ui_begin_image(token, 20, 0x2718).unwrap();
    assert_eq!(
        state.ui_snapshot(token).unwrap().update_phase,
        UiUpdatePhase::Uploading
    );
}

#[test]
fn loading_timeout_stops_when_the_image_is_armed() {
    let mut state = BridgeState::new();
    let mut body = [0x5a_u8; 256];
    body[..lcm_protocol::update::APP_MARKER_LEN].copy_from_slice(lcm_protocol::update::APP_MARKER);
    let image = lcm_protocol::update::package_app(
        lcm_protocol::update::ImageVersion::try_new(9).unwrap(),
        &body,
    )
    .unwrap();
    state.update_begin();
    for page in 0..lcm_protocol::update::APP_PAGES_U8 {
        let index = lcm_protocol::update::PageIndex::try_new(page).unwrap();
        let start = usize::from(page) * lcm_protocol::PAGE_SIZE;
        let page_bytes = <&[u8; lcm_protocol::PAGE_SIZE]>::try_from(
            &image[start..start + lcm_protocol::PAGE_SIZE],
        )
        .unwrap();
        assert_eq!(
            state.update_write_page(index, page_bytes),
            PageStatus::Accepted(index)
        );
    }
    assert_eq!(state.update_arm(lcm_protocol::crc(&image)), Ok(()));

    state.tick_ui(60_000);
    state.tick_ui(30_000);
    assert_eq!(state.update_snapshot().state, OtaState::Armed);
}

#[test]
fn status_keeps_last_good_frame_through_partial_corrupt_and_missing_end_resync() {
    let mut state = BridgeState::new();
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let first = short_frame(0x41);
    let second = short_frame(0x52);
    let third = short_frame(0x63);

    feed(&mut state, &first, &mut tx);
    assert_status_frame(&mut state, &first);

    // A partial candidate and a complete frame with a bad CRC must leave the
    // most recently accepted frame visible through CMD_STATUS.
    feed(&mut state, &second[..3], &mut tx);
    assert_status_frame(&mut state, &first);
    let mut corrupt = second;
    corrupt[3] ^= 0x80;
    feed(&mut state, &corrupt[3..], &mut tx);
    assert_status_frame(&mut state, &first);

    feed(&mut state, &third, &mut tx);
    assert_status_frame(&mut state, &third);

    // The fourth candidate has no end marker. A new start marker must resync
    // the decoder, after which the next complete frame becomes the status one.
    feed(&mut state, &second[..second.len() - 1], &mut tx);
    feed(&mut state, &first, &mut tx);
    assert_status_frame(&mut state, &first);

    feed(&mut state, &second, &mut tx);
    assert_status_frame(&mut state, &second);
}

#[test]
fn armed_update_request_returns_a_144_byte_recovery_action() {
    let mut state = BridgeState::new();
    let mut body = [0x5a_u8; 256];
    body[..lcm_protocol::update::APP_MARKER_LEN].copy_from_slice(lcm_protocol::update::APP_MARKER);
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
    assert!(state.is_ota_active());
    assert_eq!(state.update_snapshot().state, OtaState::Armed);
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
    state.record_update_sent(
        generation,
        page,
        u16::try_from(lcm_protocol::update::RESPONSE_LEN).unwrap(),
    );
    assert_eq!(state.update_snapshot().pages_sent, 1);
    assert!(state.is_ota_active());
}

#[test]
fn delayed_uart_completion_from_prior_generation_cannot_advance_new_image() {
    use lcm_protocol::update;

    let mut state = BridgeState::new();
    let old = crate::support::fallback(4);
    let new = crate::support::fallback(5);
    let mut request = [0_u8; update::REQUEST_LEN];
    request[2..7].copy_from_slice(&update::FRAME_PREFIX);
    request[8] = 7;
    assert!(vesc_protocol::seal_short_frame(&mut request));
    let mut tx = [0; MAX_TX_CHUNK];

    state
        .update_arm_fallback(old, lcm_protocol::crc(old))
        .unwrap();
    let mut offset = 0;
    let TxAction::SendPage {
        generation: old_gen,
        page,
    } = state.process_rx_until_action(&request, &mut offset, &mut tx)
    else {
        panic!("expected page from the first image");
    };
    state
        .update_arm_fallback(new, lcm_protocol::crc(new))
        .unwrap();
    offset = 0;
    let TxAction::SendPage {
        generation: new_gen,
        page: new_page,
    } = state.process_rx_until_action(&request, &mut offset, &mut tx)
    else {
        panic!("expected page from the second image");
    };
    assert_ne!(new_gen, old_gen);
    assert_eq!(new_page, page);
    assert_eq!(state.update_snapshot().state, OtaState::Sending);
    let before = state.update_snapshot();
    let written = u16::try_from(update::RESPONSE_LEN).unwrap();
    state.record_update_sent(old_gen, page, written);
    assert_eq!(state.update_snapshot(), before);
    assert_eq!(before.pages_sent, 0);

    state.record_update_sent(new_gen, new_page, written);
    assert_eq!(state.update_snapshot().pages_sent, 1);
}

#[cfg(not(target_arch = "arm"))]
mod properties;

#[test]
fn imu_poll_counts_as_app_activity_without_requesting_a_reply() {
    let mut state = BridgeState::new();
    let mut tx = [0xa5; MAX_TX_CHUNK];
    let frame = vesc_protocol::telemetry::IMU_ROLL_PITCH_REQUEST_FRAME;
    let mut offset = 0;
    assert_eq!(
        state.process_rx_until_action(&frame, &mut offset, &mut tx),
        TxAction::None
    );
    assert!(state.is_app_live());
    assert_eq!(state.hello_snapshot().frame_kind, FrameKind::App);
    assert_status_frame(&mut state, &frame);
}
