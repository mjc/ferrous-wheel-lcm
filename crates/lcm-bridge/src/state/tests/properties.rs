use super::*;
use crate::protocol::{
    CMD_SETTINGS_CANCEL, CMD_SETTINGS_GET, CMD_SETTINGS_POLL, CMD_SETTINGS_SET, CMD_STATUS,
    CMD_UI_SESSION, CMD_UPDATE_ARM, CMD_UPDATE_BEGIN, CMD_UPDATE_ENTER_OTA, CMD_UPDATE_PAGE,
    CMD_UPDATE_RESET, CMD_UPDATE_STATUS, MAX_REPLY_LEN, handle_command,
};
use lcm_protocol::settings::{
    self, SettingsAction, SettingsOp, SettingsResponse, SettingsSnapshot, SettingsStatus,
};
use lcm_protocol::update;
use proptest::collection::vec as prop_vec;
use proptest::prelude::*;
use settings_session::SettingsPhase;
use std::vec;

/// Independent contract constants for settings polling and step timeouts.
const CONTRACT_UNSUPPORTED_POLL_THRESHOLD: u8 = 6;
const CONTRACT_TIMEOUT_POLL_THRESHOLD: u8 = 12;
const CONTRACT_TIMEOUT_STEP_TICKS: u16 = 600;

const SELECTIVE_POLL_FRAME: [u8; 10] = [0x02, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];

use crate::support::{fallback, valid_image};

fn arm_bridge(state: &mut BridgeState, version: u32, fill: u8) {
    let image = valid_image(version, fill);
    state.update_begin();
    for raw_page in 0..update::APP_PAGES_U8 {
        let page = update::PageIndex::try_new(raw_page).unwrap();
        let start = usize::from(raw_page) * lcm_protocol::PAGE_SIZE;
        let bytes = <&[u8; lcm_protocol::PAGE_SIZE]>::try_from(
            &image[start..start + lcm_protocol::PAGE_SIZE],
        )
        .unwrap();
        assert_eq!(
            state.update_write_page(page, bytes),
            PageStatus::Accepted(page)
        );
    }
    assert_eq!(state.update_arm(lcm_protocol::crc(&image)), Ok(()));
}

fn request_frame(page: u8, version: u32) -> [u8; update::REQUEST_LEN] {
    let mut frame = [0_u8; update::REQUEST_LEN];
    frame[2..7].copy_from_slice(&update::FRAME_PREFIX);
    frame[8] = page;
    frame[9..13].copy_from_slice(&version.to_le_bytes());
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
}

fn refloat_poll_frame() -> [u8; 9] {
    let [h0, h1, h2] = refloat_protocol::LCM_POLL_HEADER;
    let mut frame = [0_u8; 9];
    frame[2..5].copy_from_slice(&[h0, h1, h2]);
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
}

fn settings_response_frame(
    seq: u8,
    status: SettingsStatus,
    snap: SettingsSnapshot,
) -> [u8; settings::RESPONSE_FRAME_LEN] {
    let mut frame = [0_u8; settings::RESPONSE_FRAME_LEN];
    assert!(settings::encode_response_into(
        SettingsResponse {
            seq,
            status,
            snapshot: snap,
        },
        &mut frame
    ));
    frame
}

fn valid_settings_action() -> impl Strategy<Value = SettingsAction> {
    prop_oneof![
        Just(SettingsAction::Get),
        (0..settings::HEADLIGHT_PRESET_COUNT).prop_map(SettingsAction::SetBrightness),
        (0..settings::EFFECT_COUNT).prop_map(SettingsAction::SetBarEffect),
        (0..settings::EFFECT_COUNT).prop_map(|id| SettingsAction::PreviewBarEffect(Some(id))),
        Just(SettingsAction::PreviewBarEffect(None)),
        prop_oneof![Just(70_u8), Just(80), Just(90), Just(95)]
            .prop_map(SettingsAction::SetDutyAlarm),
        any::<bool>().prop_map(SettingsAction::SetIdleTimeout),
        any::<bool>().prop_map(SettingsAction::SetLights),
        any::<bool>().prop_map(SettingsAction::SetSound),
        any::<u8>().prop_map(SettingsAction::SetPersonalColor),
        any::<u8>().prop_map(SettingsAction::PreviewPersonalColor),
    ]
}

fn valid_settings_status() -> impl Strategy<Value = SettingsStatus> {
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

fn valid_settings_snapshot() -> impl Strategy<Value = SettingsSnapshot> {
    (
        any::<u8>(),
        0..=settings::PREF_FLAGS_MASK,
        0..settings::HEADLIGHT_PRESET_COUNT,
        0..=100_u8,
        0..settings::EFFECT_COUNT,
        0..settings::EFFECT_COUNT,
        settings::DUTY_ALARM_MIN..=settings::DUTY_ALARM_MAX,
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
                SettingsSnapshot::try_new(settings::SettingsSnapshotFields {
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

fn uart_segment() -> impl Strategy<Value = std::vec::Vec<u8>> {
    prop_oneof![
        3 => Just(SELECTIVE_POLL_FRAME.to_vec()),
        2 => Just(vesc_protocol::telemetry::VALUES_REQUEST_FRAME.to_vec()),
        2 => Just(refloat_poll_frame().to_vec()),
        3 => (0..update::APP_PAGES_U8, any::<u32>())
            .prop_map(|(page, ver)| request_frame(page, ver).to_vec()),
        2 => (1_u8..=4, valid_settings_status(), valid_settings_snapshot())
            .prop_map(|(seq, status, snap)| settings_response_frame(seq, status, snap).to_vec()),
        3 => prop_vec(any::<u8>(), 0..24),
    ]
}

fn drain_with_chunks(
    state: &mut BridgeState,
    stream: &[u8],
    chunk_sizes: &[usize],
) -> std::vec::Vec<(TxAction, std::vec::Vec<u8>)> {
    let mut events = std::vec::Vec::new();
    let mut pos = 0_usize;
    let mut chunk_idx = 0_usize;
    while pos < stream.len() {
        let max_step = chunk_sizes.get(chunk_idx).copied().unwrap_or(1).max(1);
        chunk_idx = chunk_idx.saturating_add(1);
        let end = pos.saturating_add(max_step).min(stream.len());
        let chunk = &stream[pos..end];
        let mut offset = 0_usize;
        while offset < chunk.len() {
            let mut tx = [0_u8; MAX_TX_CHUNK];
            let action = state.process_rx_until_action(chunk, &mut offset, &mut tx);
            match action {
                TxAction::None => {}
                TxAction::SendPage { .. } => {
                    events.push((action, tx[..update::RESPONSE_LEN].to_vec()));
                }
                TxAction::EnterOta => {
                    events.push((action, update::ENTER_OTA_FRAME.to_vec()));
                }
                TxAction::SettingsRequest { .. } => {
                    events.push((action, tx[..settings::REQUEST_FRAME_LEN].to_vec()));
                }
                TxAction::ReplySelectiveValues | TxAction::ReplyRefloatPoll => {
                    events.push((action, std::vec::Vec::new()));
                }
            }
        }
        pos = end;
    }
    events
}

#[derive(Clone, Debug)]
enum SessionOp {
    Queue(SettingsAction),
    Cancel,
    TakeTx,
    RecordSent {
        matching_seq: bool,
        written: u16,
    },
    NoteAppPoll,
    Tick(u16),
    Response {
        matching_seq: bool,
        status: SettingsStatus,
        snapshot: SettingsSnapshot,
    },
}

fn session_op_strategy() -> impl Strategy<Value = SessionOp> {
    prop_oneof![
        4 => valid_settings_action().prop_map(SessionOp::Queue),
        2 => Just(SessionOp::Cancel),
        4 => Just(SessionOp::TakeTx),
        4 => (
            any::<bool>(),
            prop_oneof![Just(u16::try_from(settings::REQUEST_FRAME_LEN).unwrap()), 0..=20_u16],
        )
            .prop_map(|(matching_seq, written)| SessionOp::RecordSent { matching_seq, written }),
        5 => Just(SessionOp::NoteAppPoll),
        3 => prop_oneof![Just(1_u16), Just(10), Just(599), Just(600)].prop_map(SessionOp::Tick),
        4 => (any::<bool>(), valid_settings_status(), valid_settings_snapshot()).prop_map(
            |(matching_seq, status, snapshot)| SessionOp::Response {
                matching_seq,
                status,
                snapshot,
            }
        ),
    ]
}

fn next_nonzero_seq(seq: u8) -> u8 {
    let next = seq.wrapping_add(1);
    if next == 0 { 1 } else { next }
}

#[derive(Clone, Debug)]
enum BridgeOp {
    SetUart(UartStatus),
    CmdStatus,
    CmdUpdateBegin,
    CmdUpdateArmValid {
        version: u32,
        fill: u8,
    },
    CmdUpdateEnterOta,
    CmdUpdateReset,
    CmdUpdateStatus,
    CmdSettingsGet,
    CmdSettingsSet {
        op: u8,
        value: u8,
    },
    CmdSettingsPoll,
    CmdSettingsCancel,
    PollSelective,
    SettingsReply {
        seq: u8,
        status: SettingsStatus,
        snapshot: SettingsSnapshot,
    },
    BootloaderReq {
        page: u8,
        version: u32,
    },
    TickSettings(u16),
}

fn bridge_op_strategy() -> impl Strategy<Value = BridgeOp> {
    prop_oneof![
        1 => prop_oneof![Just(UartStatus::Ready), Just(UartStatus::Busy), Just(UartStatus::Unavailable)]
            .prop_map(BridgeOp::SetUart),
        2 => Just(BridgeOp::CmdStatus),
        2 => Just(BridgeOp::CmdUpdateBegin),
        2 => (1_u32..=10, any::<u8>()).prop_map(|(version, fill)| BridgeOp::CmdUpdateArmValid { version, fill }),
        2 => Just(BridgeOp::CmdUpdateEnterOta),
        2 => Just(BridgeOp::CmdUpdateReset),
        2 => Just(BridgeOp::CmdUpdateStatus),
        3 => Just(BridgeOp::CmdSettingsGet),
        3 => (any::<u8>(), any::<u8>()).prop_map(|(op, value)| BridgeOp::CmdSettingsSet { op, value }),
        2 => Just(BridgeOp::CmdSettingsPoll),
        2 => Just(BridgeOp::CmdSettingsCancel),
        3 => Just(BridgeOp::PollSelective),
        2 => (1_u8..=8, valid_settings_status(), valid_settings_snapshot())
            .prop_map(|(seq, status, snapshot)| BridgeOp::SettingsReply { seq, status, snapshot }),
        2 => (0..update::APP_PAGES_U8, 1_u32..=10)
            .prop_map(|(page, version)| BridgeOp::BootloaderReq { page, version }),
        2 => prop_oneof![Just(1_u16), Just(600)].prop_map(BridgeOp::TickSettings),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn mismatched_settings_intents_preserve_active_and_pending_requests(
        action in valid_settings_action(),
        pending_hue in any::<u8>(),
        unknown_kind in 4_u8..=u8::MAX,
        request_id in any::<u8>(),
    ) {
        let mut state = BridgeState::new();
        let token = state.ui_open().token;
        let [lo, hi] = token.as_u16().to_le_bytes();
        let mut reply = [0; MAX_REPLY_LEN];
        let mut tx = [0; MAX_TX_CHUNK];

        let read = SettingsIntent::from_raw(SettingsIntentKind::Read, 0, 0).unwrap();
        prop_assert_eq!(
            state.ui_queue_settings(token, read),
            Ok(SettingsRequest::Start(SettingsAction::Get))
        );
        let read_seq = state.settings_snapshot().seq;
        let request_len = u16::try_from(settings::REQUEST_FRAME_LEN).unwrap();
        state.record_settings_sent(read_seq, request_len);
        let read_response = settings_response_frame(read_seq, SettingsStatus::Ok, SettingsSnapshot::empty());
        feed(&mut state, &read_response, &mut tx);
        state.tick_ui(0);

        let preview = SettingsIntent::from_raw(SettingsIntentKind::Preview, 2, 0x84).unwrap();
        let commit = SettingsIntent::from_raw(SettingsIntentKind::Commit, 7, pending_hue).unwrap();
        prop_assert_eq!(
            state.ui_queue_settings(token, preview),
            Ok(SettingsRequest::Start(SettingsAction::PreviewBarEffect(Some(4))))
        );
        prop_assert_eq!(state.ui_queue_settings(token, commit), Ok(SettingsRequest::Queued));

        let (op, value) = action.to_raw();
        let valid_kind = match op {
            SettingsOp::Get => 0,
            SettingsOp::PreviewPersonalColor => 1,
            SettingsOp::SetBarEffect if value == settings::BAR_EFFECT_CLEAR_PREVIEW => 2,
            SettingsOp::SetBarEffect if value & settings::BAR_EFFECT_PREVIEW_FLAG != 0 => 1,
            _ => 3,
        };
        let poll = [CMD_UI_SESSION, 1, lo, hi];
        let mut before = [0; MAX_REPLY_LEN];
        let before_len = handle_command(&mut state, &poll, &mut before).unwrap();
        for kind in [0, 1, 2, 3, unknown_kind] {
            if kind == valid_kind {
                continue;
            }
            let packet = [CMD_UI_SESSION, 3, lo, hi, request_id, 4, kind, op.id(), value];
            let len = handle_command(&mut state, &packet, &mut reply).unwrap();
            prop_assert_eq!(&reply[..len], &[CMD_UI_SESSION, 3, 3, lo, hi, request_id]);
            let after_len = handle_command(&mut state, &poll, &mut reply).unwrap();
            prop_assert_eq!(&reply[..after_len], &before[..before_len]);
        }

        for expected in [
            SettingsAction::PreviewBarEffect(Some(4)),
            SettingsAction::SetPersonalColor(pending_hue),
        ] {
            let seq = state.settings.take_tx_into(&mut tx).unwrap();
            let payload = vesc_protocol::parse_short_frame(&tx[..usize::from(request_len)]).unwrap();
            prop_assert_eq!(
                settings::decode_request_payload(payload),
                Some(settings::SettingsRequest { seq, action: expected })
            );
            state.record_settings_sent(seq, request_len);
            let response = settings_response_frame(seq, SettingsStatus::Ok, SettingsSnapshot::empty());
            feed(&mut state, &response, &mut tx);
            state.tick_ui(0);
        }
        let snapshot = state.ui_snapshot(token).unwrap();
        prop_assert_eq!(snapshot.settings_current, None);
        prop_assert_eq!(snapshot.settings.phase, SettingsPhase::Done);
    }

    #[test]
    fn transport_segmentation_matches_single_byte_processing(
        segments in prop_vec(uart_segment(), 1..14),
        chunk_sizes in prop_vec(1_usize..=80, 1..64),
        arm_ota in any::<bool>(),
        queue_settings in any::<bool>(),
        queue_enter_ota in any::<bool>(),
    ) {
        let mut stream = std::vec::Vec::new();
        for seg in segments {
            stream.extend_from_slice(&seg);
        }

        let mut byte_state = BridgeState::new();
        let mut chunk_state = BridgeState::new();
        for s in [&mut byte_state, &mut chunk_state] {
            s.set_uart_status(UartStatus::Ready);
            if arm_ota {
                arm_bridge(s, 9, 0x42);
                if queue_enter_ota {
                    assert!(s.queue_update_enter_ota());
                }
            } else if queue_settings {
                let _ = s.queue_settings(SettingsAction::Get);
            }
        }

        let single_events = drain_with_chunks(&mut byte_state, &stream, &[1]);
        let segmented_events = drain_with_chunks(&mut chunk_state, &stream, &chunk_sizes);

        prop_assert_eq!(segmented_events, single_events);
        prop_assert_eq!(chunk_state.status_snapshot(), byte_state.status_snapshot());
        prop_assert_eq!(chunk_state.update_snapshot(), byte_state.update_snapshot());
        prop_assert_eq!(chunk_state.settings_snapshot(), byte_state.settings_snapshot());
    }

    #[test]
    fn captured_frame_tracks_last_valid_short_frame_across_noise(
        frames in prop_vec(
            prop_oneof![
                prop_vec(any::<u8>(), 1..=(MAX_CAPTURED_FRAME - 5)).prop_map(|payload| {
                    let mut frame = std::vec::Vec::with_capacity(payload.len() + 5);
                    frame.push(0x02);
                    frame.push(u8::try_from(payload.len()).unwrap());
                    frame.extend_from_slice(&payload);
                    let crc = lcm_protocol::crc(&payload).to_be_bytes();
                    frame.extend_from_slice(&crc);
                    frame.push(0x03);
                    (true, frame)
                }),
                prop_vec(any::<u8>().prop_filter("avoid accidental valid framing", |b| *b != 0x02 && *b != 0x03), 1..20)
                    .prop_map(|noise| (false, noise)),
            ],
            1..20,
        ),
    ) {
        let mut state = BridgeState::new();
        let mut total_bytes = 0_u32;
        let mut valid_count = 0_u32;
        let mut last_valid: Option<std::vec::Vec<u8>> = None;
        let mut tx = [0_u8; MAX_TX_CHUNK];

        for (is_valid, bytes) in frames {
            total_bytes = total_bytes.wrapping_add(u32::try_from(bytes.len()).unwrap());
            for b in &bytes {
                let _ = state.push_rx_byte(*b, &mut tx);
            }
            if is_valid {
                valid_count = valid_count.wrapping_add(1);
                last_valid = Some(bytes);
            }
        }

        let snap = state.status_snapshot();
        prop_assert_eq!(snap.rx_bytes, total_bytes);
        prop_assert_eq!(snap.rx_frames, valid_count);
        if let Some(expected) = last_valid {
            prop_assert_eq!(snap.last_frame, expected.as_slice());
        } else {
            prop_assert!(snap.last_frame.is_empty());
        }
    }

    #[test]
    fn settings_session_model_matches_transitions_and_thresholds(
        ops in prop_vec(session_op_strategy(), 1..80),
    ) {
        let mut session = settings_session::SettingsSession::new();
        let mut phase = SettingsPhase::Idle;
        let mut seq = 0_u8;
        let mut op_code = 0_u8;
        let mut value = 0_u8;
        let mut has_snapshot = false;
        let mut last_status = SettingsStatus::Ok;
        let mut snapshot = SettingsSnapshot::default();
        let mut polls_after_tx = 0_u8;
        let mut ticks_waited = 0_u16;
        let mut get_retries_left = 0_u8;

        for op in ops {
            match op {
                SessionOp::Queue(action) => {
                    seq = next_nonzero_seq(seq);
                    let (raw_op, raw_val) = action.to_raw();
                    op_code = raw_op.id();
                    value = raw_val;
                    phase = SettingsPhase::Queued;
                    polls_after_tx = 0;
                    ticks_waited = 0;
                    get_retries_left = u8::from(action == SettingsAction::Get && !has_snapshot);
                    prop_assert_eq!(session.queue(action), seq);
                    prop_assert_ne!(seq, 0);
                }
                SessionOp::Cancel => {
                    seq = next_nonzero_seq(seq);
                    phase = SettingsPhase::Idle;
                    polls_after_tx = 0;
                    ticks_waited = 0;
                    get_retries_left = 0;
                    session.cancel();
                    prop_assert_ne!(seq, 0);
                }
                SessionOp::TakeTx => {
                    let mut out = [0_u8; MAX_TX_CHUNK];
                    let got = session.take_tx_into(&mut out);
                    if phase == SettingsPhase::Queued {
                        let got_seq = got.expect("queued session must encode request");
                        prop_assert_eq!(got_seq, seq);
                        let payload = vesc_protocol::parse_short_frame(
                            &out[..settings::REQUEST_FRAME_LEN],
                        )
                        .expect("encoded request must be a valid short frame");
                        let decoded = settings::decode_request_payload(payload)
                            .expect("encoded request must decode");
                        prop_assert_eq!(decoded.seq, seq);
                        prop_assert_eq!(decoded.action.to_raw().0.id(), op_code);
                        prop_assert_eq!(decoded.action.to_raw().1, value);
                    } else {
                        prop_assert_eq!(got, None);
                    }
                }
                SessionOp::RecordSent {
                    matching_seq,
                    written,
                } => {
                    let supplied_seq = if matching_seq { seq } else { seq.wrapping_add(1) };
                    session.record_tx_sent(supplied_seq, written);
                    if phase == SettingsPhase::Queued
                        && supplied_seq == seq
                        && usize::from(written) == settings::REQUEST_FRAME_LEN
                    {
                        phase = SettingsPhase::WaitingReply;
                        polls_after_tx = 0;
                        ticks_waited = 0;
                    }
                }
                SessionOp::NoteAppPoll => {
                    session.note_app_poll();
                    if phase == SettingsPhase::WaitingReply {
                        polls_after_tx = polls_after_tx.saturating_add(1);
                        if !has_snapshot && polls_after_tx >= CONTRACT_UNSUPPORTED_POLL_THRESHOLD {
                            if get_retries_left > 0 {
                                get_retries_left = get_retries_left.saturating_sub(1);
                                polls_after_tx = 0;
                                ticks_waited = 0;
                                phase = SettingsPhase::Queued;
                            } else {
                                phase = SettingsPhase::Unsupported;
                            }
                        } else if has_snapshot && polls_after_tx >= CONTRACT_TIMEOUT_POLL_THRESHOLD {
                            phase = SettingsPhase::Timeout;
                        }
                    }
                }
                SessionOp::Tick(count) => {
                    for _ in 0..count {
                        session.tick();
                        if matches!(phase, SettingsPhase::Queued | SettingsPhase::WaitingReply) {
                            ticks_waited = ticks_waited.saturating_add(1);
                            if ticks_waited >= CONTRACT_TIMEOUT_STEP_TICKS {
                                phase = SettingsPhase::Timeout;
                            }
                        }
                    }
                }
                SessionOp::Response {
                    matching_seq,
                    status,
                    snapshot: resp_snap,
                } => {
                    let resp_seq = if matching_seq { seq } else { seq.wrapping_add(1) };
                    let accepted = session.handle_response(SettingsResponse {
                        seq: resp_seq,
                        status,
                        snapshot: resp_snap,
                    });
                    if phase == SettingsPhase::WaitingReply && resp_seq == seq {
                        prop_assert!(accepted);
                        snapshot = resp_snap;
                        has_snapshot = true;
                        last_status = status;
                        phase = SettingsPhase::Done;
                        polls_after_tx = 0;
                        ticks_waited = 0;
                        get_retries_left = 0;
                    } else {
                        prop_assert!(!accepted);
                    }
                }
            }

            let snap = session.poll_snapshot();
            prop_assert_eq!(snap.phase, phase);
            prop_assert_eq!(snap.seq, seq);
            prop_assert_eq!(snap.op, op_code);
            prop_assert_eq!(snap.has_snapshot, has_snapshot);
            prop_assert_eq!(snap.status, last_status);
            prop_assert_eq!(snap.snapshot, &snapshot);
            prop_assert_eq!(
                session.is_in_flight(),
                matches!(phase, SettingsPhase::Queued | SettingsPhase::WaitingReply)
            );
            prop_assert_eq!(session.has_snapshot(), has_snapshot);
        }
    }

    #[test]
    fn settings_seq_wraparound_never_emits_zero(cycles in 250..600_usize) {
        let mut session = settings_session::SettingsSession::new();
        let mut prev = 0_u8;
        for i in 0..cycles {
            let seq = session.queue(SettingsAction::Get);
            prop_assert_ne!(seq, 0);
            if prev == u8::MAX {
                prop_assert_eq!(seq, 1);
            } else {
                prop_assert_eq!(seq, prev + 1);
            }
            prev = seq;
            if i % 3 == 0 {
                session.cancel();
                let after_cancel = session.poll_snapshot().seq;
                prop_assert_ne!(after_cancel, 0);
                prev = after_cancel;
            }
        }
    }

    #[test]
    fn update_enter_ota_is_session_bound_and_single_shot(
        rearm_before_poll in any::<bool>(),
        reset_before_poll in any::<bool>(),
        send_loader_req_first in any::<bool>(),
        use_fallback in any::<bool>(),
    ) {
        let mut state = BridgeState::new();
        if use_fallback {
            let fallback = fallback(5);
            prop_assert_eq!(state.update_arm_fallback(fallback, lcm_protocol::crc(fallback)), Ok(()));
        } else {
            arm_bridge(&mut state, 5, 0xaa);
        }
        prop_assert!(state.queue_update_enter_ota());

        if reset_before_poll {
            state.update_reset();
        } else if rearm_before_poll {
            arm_bridge(&mut state, 6, 0xbb);
        }

        let mut tx = [0_u8; MAX_TX_CHUNK];
        if send_loader_req_first {
            let req = request_frame(0, 1);
            let mut offset = 0;
            let _ = state.process_rx_until_action(&req, &mut offset, &mut tx);
        }

        let mut offset = 0;
        let action = state.process_rx_until_action(&SELECTIVE_POLL_FRAME, &mut offset, &mut tx);
        let should_emit = !reset_before_poll && !rearm_before_poll && !send_loader_req_first;
        if should_emit {
            let TxAction::EnterOta = action else {
                return Err(TestCaseError::fail(std::format!(
                    "expected ENTER_OTA action, got {action:?}"
                )));
            };
            prop_assert_eq!(
                vesc_protocol::parse_short_frame(&update::ENTER_OTA_FRAME),
                Some(&[
                    vesc_protocol::comm::COMM_CUSTOM_APP_DATA,
                    0xf5,
                    b'P',
                    b'V',
                    0xfd,
                ][..])
            );

            // Subsequent poll must not emit a duplicate ENTER_OTA frame.
            offset = 0;
            let second = state.process_rx_until_action(&SELECTIVE_POLL_FRAME, &mut offset, &mut tx);
            prop_assert_eq!(second, TxAction::ReplySelectiveValues);
        } else {
            prop_assert_eq!(action, TxAction::ReplySelectiveValues);
        }
    }

    #[test]
    fn bridge_state_enforces_mutual_exclusion_and_ui_status_consistency(
        ops in prop_vec(bridge_op_strategy(), 1..80),
    ) {
        let mut state = BridgeState::new();
        let mut reply = [0_u8; MAX_REPLY_LEN];
        let mut tx = [0_u8; MAX_TX_CHUNK];

        for op in ops {
            match op {
                BridgeOp::SetUart(status) => state.set_uart_status(status),
                BridgeOp::CmdStatus => {
                    let len = handle_command(&mut state, &[CMD_STATUS], &mut reply).unwrap();
                    let snap = state.status_snapshot();
                    prop_assert_eq!(len, 15 + snap.last_frame.len());
                    prop_assert_eq!(reply[0], CMD_STATUS);
                    prop_assert_eq!(reply[1], snap.uart_status.as_u8());
                    prop_assert_eq!(u32::from_le_bytes(reply[2..6].try_into().unwrap()), snap.rx_bytes);
                    prop_assert_eq!(u32::from_le_bytes(reply[6..10].try_into().unwrap()), snap.tx_bytes);
                    prop_assert_eq!(u32::from_le_bytes(reply[10..14].try_into().unwrap()), snap.rx_frames);
                    prop_assert_eq!(usize::from(reply[14]), snap.last_frame.len());
                }
                BridgeOp::CmdUpdateBegin => {
                    let was_active = state.update_snapshot().state.is_active();
                    let was_settings = state.is_settings_in_flight();
                    let len = handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply).unwrap();
                    prop_assert_eq!(len, 2);
                    prop_assert_eq!(reply[1], u8::from(was_active || was_settings));
                }
                BridgeOp::CmdUpdateArmValid { version, fill } => {
                    let len = handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply).unwrap();
                    prop_assert_eq!(len, 2);
                    if reply[1] == 0 {
                        let img = valid_image(version, fill);
                        for raw in 0..update::APP_PAGES_U8 {
                            let mut pkt = std::vec![CMD_UPDATE_PAGE, raw];
                            let start = usize::from(raw) * lcm_protocol::PAGE_SIZE;
                            pkt.extend_from_slice(&img[start..start + lcm_protocol::PAGE_SIZE]);
                            let n = handle_command(&mut state, &pkt, &mut reply).unwrap();
                            prop_assert_eq!(&reply[..n], &[CMD_UPDATE_PAGE, raw]);
                        }
                        let [hi, lo] = lcm_protocol::crc(&img).to_be_bytes();
                        let n = handle_command(&mut state, &[CMD_UPDATE_ARM, hi, lo], &mut reply).unwrap();
                        prop_assert_eq!(&reply[..n], &[CMD_UPDATE_ARM, 0]);
                    }
                }
                BridgeOp::CmdUpdateEnterOta => {
                    let was_settings = state.is_settings_in_flight();
                    let was_armed = state.is_ota_active();
                    let len = handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply).unwrap();
                    prop_assert_eq!(len, 2);
                    prop_assert_eq!(reply[1], u8::from(was_settings || !was_armed));
                }
                BridgeOp::CmdUpdateReset => {
                    let len = handle_command(&mut state, &[CMD_UPDATE_RESET], &mut reply).unwrap();
                    prop_assert_eq!(&reply[..len], &[CMD_UPDATE_RESET, 0]);
                }
                BridgeOp::CmdUpdateStatus => {
                    let len = handle_command(&mut state, &[CMD_UPDATE_STATUS], &mut reply).unwrap();
                    let snap = state.update_snapshot();
                    prop_assert_eq!(len, 12);
                    prop_assert_eq!(reply[0], CMD_UPDATE_STATUS);
                    prop_assert_eq!(reply[1], snap.state.as_u8());
                    prop_assert_eq!(reply[2], snap.pages_sent);
                    prop_assert_eq!(reply[3], snap.req_page);
                    prop_assert_eq!(
                        u32::from_le_bytes(reply[4..8].try_into().unwrap()),
                        snap.req_version
                    );
                    prop_assert_eq!(
                        u32::from_le_bytes(reply[8..12].try_into().unwrap()),
                        snap.confirm_version
                    );
                }
                BridgeOp::CmdSettingsGet => {
                    let busy_ota = state.is_update_busy();
                    let busy_settings = state.is_settings_in_flight();
                    let ready = state.uart_status() == UartStatus::Ready;
                    let len = handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply).unwrap();
                    prop_assert_eq!(len, 3);
                    let expected_ack = if busy_ota {
                        1
                    } else if busy_settings {
                        2
                    } else if !ready {
                        3
                    } else {
                        0
                    };
                    prop_assert_eq!(reply[1], expected_ack);
                }
                BridgeOp::CmdSettingsSet { op, value } => {
                    let busy_ota = state.is_update_busy();
                    let busy_settings = state.is_settings_in_flight();
                    let ready = state.uart_status() == UartStatus::Ready;
                    let has_snap = state.has_settings_snapshot();
                    let valid_set = matches!(
                        SettingsAction::from_raw(op, value),
                        Some(action) if action != SettingsAction::Get
                    );
                    let len = handle_command(&mut state, &[CMD_SETTINGS_SET, op, value], &mut reply).unwrap();
                    prop_assert_eq!(len, 3);
                    let expected_ack = if busy_ota {
                        1
                    } else if busy_settings {
                        2
                    } else if !ready {
                        3
                    } else if !has_snap {
                        4
                    } else if !valid_set {
                        5
                    } else {
                        0
                    };
                    prop_assert_eq!(reply[1], expected_ack);
                }
                BridgeOp::CmdSettingsPoll => {
                    let len = handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply).unwrap();
                    let snap = state.settings_snapshot();
                    prop_assert_eq!(len, 14);
                    prop_assert_eq!(reply[0], CMD_SETTINGS_POLL);
                    prop_assert_eq!(reply[1], snap.phase.id());
                    prop_assert_eq!(reply[2], snap.seq);
                    prop_assert_eq!(reply[3], snap.op);
                    prop_assert_eq!(reply[4], u8::from(snap.has_snapshot));
                    prop_assert_eq!(reply[5], snap.status.id());
                    prop_assert_eq!(
                        &reply[6..14],
                        &[
                            snap.snapshot.guard_flags(),
                            snap.snapshot.pref_flags(),
                            snap.snapshot.headlight_preset(),
                            snap.snapshot.headlight_brightness(),
                            snap.snapshot.idle_effect(),
                            snap.snapshot.ride_effect(),
                            snap.snapshot.duty_alert_pct(),
                            snap.snapshot.personal_color_hue(),
                        ]
                    );
                }
                BridgeOp::CmdSettingsCancel => {
                    let len = handle_command(&mut state, &[CMD_SETTINGS_CANCEL], &mut reply).unwrap();
                    prop_assert_eq!(&reply[..len], &[CMD_SETTINGS_CANCEL, 0]);
                }
                BridgeOp::PollSelective => {
                    let mut offset = 0;
                    let action = state.process_rx_until_action(&SELECTIVE_POLL_FRAME, &mut offset, &mut tx);
                    if let TxAction::SettingsRequest { seq } = action {
                        state.record_settings_sent(
                            seq,
                            u16::try_from(settings::REQUEST_FRAME_LEN).unwrap(),
                        );
                    }
                }
                BridgeOp::SettingsReply { seq, status, snapshot } => {
                    let frame = settings_response_frame(seq, status, snapshot);
                    let mut offset = 0;
                    let _ = state.process_rx_until_action(&frame, &mut offset, &mut tx);
                }
                BridgeOp::BootloaderReq { page, version } => {
                    let frame = request_frame(page, version);
                    let mut offset = 0;
                    if let TxAction::SendPage { generation, page } =
                        state.process_rx_until_action(&frame, &mut offset, &mut tx)
                    {
                        state.record_update_sent(
                            generation,
                            page,
                            u16::try_from(update::RESPONSE_LEN).unwrap(),
                        );
                    }
                }
                BridgeOp::TickSettings(count) => {
                    for _ in 0..count {
                        state.tick_settings();
                    }
                }
            }

            // Core safety invariant: firmware update and remote settings are never concurrently active.
            prop_assert!(!(state.is_update_busy() && state.is_settings_in_flight()));
        }
    }
}
