//! Exercise both ends of the actual LCM poll loop. Only the peripherals and
//! motor sensor readings are simulated. No direct access to App preferences.

use super::*;
use hk32f030m::{EEPROM_SIZE, EepromRegion};
use lcm_core::{Headlight, MAX_FRAME};
use lcm_fw::app::{App, AppAction, Platform};

struct Board {
    bridge: BridgeState,
    eeprom: [u8; EEPROM_SIZE],
    writes: usize,
    displaced_probes: usize,
    erpm: f32,
    pads: refloat_protocol::FootpadState,
    answer_refloat: bool,
    fail_writes: bool,
}

impl Board {
    fn parked() -> Self {
        let mut bridge = BridgeState::new();
        bridge.set_uart_status(UartStatus::Ready);
        Self {
            bridge,
            eeprom: [0xff; EEPROM_SIZE],
            writes: 0,
            displaced_probes: 0,
            erpm: 0.0,
            pads: refloat_protocol::FootpadState::None,
            answer_refloat: true,
            fail_writes: false,
        }
    }

    fn advance(&mut self, app: &mut App, polls: usize) {
        for _ in 0..polls {
            assert_eq!(app.step(self, &mut [0; MAX_FRAME]), AppAction::Continue);
        }
    }

    // Use the same request and result bytes as VESC Tool. A successful
    // enqueue alone must never stand in for a reply from the running app.
    fn transact(&mut self, app: &mut App, request: &[u8]) -> [u8; 14] {
        let ack = self.command(request);
        assert_eq!(ack[..2], [request[0], 0]);
        let op = request.get(1).copied().unwrap_or(0);
        for _ in 0..8 {
            self.advance(app, 1);
            let poll: [u8; 14] = self.command(&[0x42]).try_into().unwrap();
            if poll[1] == 3 {
                assert_eq!(poll[..5], [0x42, 3, ack[2], op, 1]);
                return poll;
            }
        }
        panic!("no board response to {request:?}");
    }

    fn command(&mut self, packet: &[u8]) -> std::vec::Vec<u8> {
        let mut reply = [0; MAX_REPLY_LEN];
        let len = handle_command(&mut self.bridge, packet, &mut reply).expect("bridge command");
        reply[..len].to_vec()
    }
}

impl Platform for Board {
    type WriteError = ();

    fn exchange_uart_frame(&mut self, tx: &[u8], rx: &mut [u8]) -> Option<usize> {
        let mut reply = [0; MAX_TX_CHUNK];
        let mut offset = 0;
        let action = self
            .bridge
            .process_rx_until_action(tx, &mut offset, &mut reply);
        assert_eq!(offset, tx.len());
        let len = match action {
            TxAction::None => return None,
            TxAction::SendPage { .. } => panic!("settings must not start an update"),
            TxAction::EnterOta => {
                let frame = &lcm_protocol::update::ENTER_OTA_FRAME;
                rx.get_mut(..frame.len())?.copy_from_slice(frame);
                return Some(frame.len());
            }
            TxAction::SettingsRequest { seq } => {
                if tx[2..].starts_with(&refloat_protocol::LCM_POLL_HEADER) {
                    self.displaced_probes += 1;
                }
                let len = lcm_protocol::settings::REQUEST_FRAME_LEN;
                self.bridge
                    .record_settings_sent(seq, u16::try_from(len).unwrap());
                len
            }
            TxAction::ReplySelectiveValues => {
                let sample = vesc_protocol::telemetry::SelectiveValuesLcm::try_from_telemetry_f32(
                    0.0, 0.0, self.erpm, 60.0, 0.75, false, 0,
                )
                .unwrap();
                let frame = sample.encode_frame();
                reply[..frame.len()].copy_from_slice(&frame);
                frame.len()
            }
            TxAction::ReplyRefloatPoll => {
                if !self.answer_refloat {
                    return None;
                }
                let poll = refloat_protocol::LcmMotorSample {
                    input_current_amps: 0.0,
                    duty_ratio: 0.0,
                    erpm: self.erpm,
                    input_volts: 60.0,
                    fault_active: false,
                    fault_wire_code: 0,
                }
                .try_to_poll_reply(
                    self.pads,
                    refloat_protocol::LcmStationaryThresholds::DEFAULT,
                )
                .unwrap();
                refloat_protocol::encode_lcm_poll_reply_frame_into(&poll, &mut reply).unwrap()
            }
        };
        rx[..len].copy_from_slice(&reply[..len]);
        Some(len)
    }

    fn read_eeprom_into<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        dst: &mut [u8; N],
    ) -> bool {
        dst.copy_from_slice(&self.eeprom[region.range()]);
        true
    }

    fn write_eeprom<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        data: &[u8; N],
    ) -> Result<(), Self::WriteError> {
        self.writes += 1;
        if self.fail_writes {
            return Err(());
        }
        self.eeprom[region.range()].copy_from_slice(data);
        Ok(())
    }

    fn button_pressed(&self) -> bool {
        false
    }
    fn pet_watchdog(&mut self) {}
    fn set_headlights(&mut self, _: Headlight) {}
    fn set_buzzer(&mut self, _: bool) {}
    fn set_status_led(&mut self, _: bool) {}
    fn delay_ms(&mut self, _: u32) {}
    fn show_pixels(&mut self, _: &[[u8; 3]; 10]) {}
}

#[test]
fn settings_readback_keeps_telemetry_fresh_across_refloat_probes() {
    use lcm_protocol::settings::{GUARD_CAN_WRITE, GUARD_STATIONARY, GUARD_TELEMETRY_FRESH};
    const PARKED: u8 = GUARD_CAN_WRITE | GUARD_STATIONARY | GUARD_TELEMETRY_FRESH;

    // Exercise both direct Refloat poll replies (normal bridge path) and VESC fallback.
    for (answer_refloat, expected_min_probes) in [(true, 3), (false, 2)] {
        let mut board = Board::parked();
        board.answer_refloat = answer_refloat;
        let mut app = App::new(&mut board);
        board.advance(&mut app, 12);
        for i in 0..102 {
            let read = board.transact(&mut app, &[0x40]);
            assert_eq!(
                read[6] & PARKED,
                PARKED,
                "lost parked telemetry on read {i} (answer_refloat={answer_refloat})"
            );
        }
        assert!(board.displaced_probes >= expected_min_probes);
        assert_eq!(board.writes, 0);
    }
}

#[test]
fn refloat_poll_reply_enables_parked_ota_and_blocks_footpads_or_motion() {
    let mut board = Board::parked();
    let mut app = App::new(&mut board);
    board.advance(&mut app, 4);

    // Arm a staged image and queue ENTER_OTA while a footpad is pressed: must stay blocked.
    let img = support::valid_image(2, 0x5a);
    let mut reply = [0; MAX_REPLY_LEN];
    assert_eq!(
        handle_command(&mut board.bridge, &[CMD_UPDATE_BEGIN], &mut reply),
        Some(2)
    );
    for page in 0..lcm_protocol::update::APP_PAGES_U8 {
        let mut pkt = std::vec![CMD_UPDATE_PAGE, page];
        let start = usize::from(page) * lcm_protocol::PAGE_SIZE;
        pkt.extend_from_slice(&img[start..start + lcm_protocol::PAGE_SIZE]);
        assert_eq!(handle_command(&mut board.bridge, &pkt, &mut reply), Some(2));
    }
    let mut arm = [CMD_UPDATE_ARM, 0, 0];
    arm[1..3].copy_from_slice(&lcm_protocol::crc(&img).to_be_bytes());
    assert_eq!(handle_command(&mut board.bridge, &arm, &mut reply), Some(2));

    board.pads = refloat_protocol::FootpadState::Left;
    board.advance(&mut app, 2);
    assert_eq!(
        handle_command(&mut board.bridge, &[CMD_UPDATE_ENTER_OTA], &mut reply),
        Some(2)
    );
    assert_eq!(
        app.step(&mut board, &mut [0; MAX_FRAME]),
        AppAction::Continue
    );

    // Moving wheel must also keep ENTER_OTA blocked.
    board.pads = refloat_protocol::FootpadState::None;
    board.erpm = 200.0;
    board.advance(&mut app, 2);
    assert_eq!(
        handle_command(&mut board.bridge, &[CMD_UPDATE_ENTER_OTA], &mut reply),
        Some(2)
    );
    assert_eq!(
        app.step(&mut board, &mut [0; MAX_FRAME]),
        AppAction::Continue
    );

    // Parked with clear footpads accepts ENTER_OTA on the next poll.
    board.erpm = 0.0;
    board.advance(&mut app, 2);
    assert_eq!(
        handle_command(&mut board.bridge, &[CMD_UPDATE_ENTER_OTA], &mut reply),
        Some(2)
    );
    assert_eq!(
        app.step(&mut board, &mut [0; MAX_FRAME]),
        AppAction::EnterOta
    );
}

#[test]
fn edits_cross_uart_and_survive_a_board_restart() {
    let mut board = Board::parked();
    let mut app = App::new(&mut board);
    board.advance(&mut app, 12);
    let initial = board.transact(&mut app, &[0x40]);
    assert_eq!(initial[5..], [0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0]);
    assert_eq!(board.writes, 0);
    for (op, value) in [(1, 2), (2, 13), (3, 90), (4, 0), (5, 0), (6, 0)] {
        let result = board.transact(&mut app, &[0x41, op, value]);
        assert_eq!(result[5], 0, "operation {op} failed: {result:?}");
        assert_ne!(result[6] & 0x80, 0);
    }
    assert_eq!(board.writes, 12, "each edit updates both EEPROM copies");
    let mut rebooted = App::new(&mut board);
    board.advance(&mut rebooted, 12);
    let readback = board.transact(&mut rebooted, &[0x40]);
    assert_eq!(readback[5..], [0, 0x87, 0x08, 2, 40, 13, 13, 90, 0]);

    board.erpm = 800.0;
    board.advance(&mut rebooted, 3);
    let rejected = board.transact(&mut rebooted, &[0x41, 3, 70]);
    assert_eq!(rejected[5], 1);
    assert_eq!(rejected[12], 90);
    assert_eq!(board.writes, 12);
}

#[test]
fn exhausted_retries_do_not_turn_an_unsaved_value_into_a_success() {
    let mut board = Board::parked();
    let mut app = App::new(&mut board);
    board.advance(&mut app, 12);
    board.transact(&mut app, &[0x40]);
    board.fail_writes = true;
    let failed = board.transact(&mut app, &[0x41, 3, 80]);
    assert_eq!(failed[5], 8);
    board.advance(&mut app, 30);
    let after = board.transact(&mut app, &[0x40]);
    assert_eq!(after[6] & 0x80, 0, "RAM still differs from EEPROM");
    board.fail_writes = false;
    let retried = board.transact(&mut app, &[0x41, 3, 80]);
    assert_eq!(retried[5], 0);
    let mut rebooted = App::new(&mut board);
    board.advance(&mut rebooted, 12);
    assert_eq!(board.transact(&mut rebooted, &[0x40])[12], 80);
}

// Model the six preference bytes returned to VESC Tool without using the
// firmware's preference setters or its EEPROM codec.
fn edit() -> impl proptest::strategy::Strategy<Value = [u8; 3]> {
    use proptest::prelude::*;
    prop_oneof![
        (0..4u8).prop_map(|v| [0x41, 1, v]),
        (0..=24u8).prop_map(|v| [0x41, 2, v]),
        proptest::sample::select(&[70u8, 80, 90, 95][..]).prop_map(|v| [0x41, 3, v]),
        (4..=6u8, 0..=1u8).prop_map(|(op, v)| [0x41, op, v]),
    ]
}

fn apply_edit(
    [flags, preset, percent, idle, ride, duty, _hue]: &mut [u8; 7],
    [_, op, value]: [u8; 3],
) {
    match op {
        1 => {
            *preset = value;
            *percent = [100, 70, 40, 15][usize::from(value)];
        }
        2 => {
            *idle = value;
            *ride = if value == 2 { 5 } else { value };
            *flags = (*flags & !4) | (u8::from(value != 0) << 2);
        }
        3 => *duty = value,
        4..=6 => {
            let mask = [0x10, 0x06, 0x01][usize::from(op - 4)];
            *flags = (*flags & !mask) | (value * mask);
        }
        _ => panic!("unexpected settings op: {op}"),
    }
}

proptest::proptest! {
    #[test]
    fn settings_edits_are_idempotent_and_survive_restart(
        edits in proptest::collection::vec(edit(), 1..24),
    ) {
        let mut board = Board::parked();
        let mut app = App::new(&mut board);
        board.advance(&mut app, 12);
        let mut expected = [0x1f, 0, 100, 2, 5, 70, 0];
        let initial = board.transact(&mut app, &[0x40]);
        proptest::prop_assert_eq!(&initial[7..], &expected);
        let mut writes = 0;
        for request in edits {
            let previous = expected;
            apply_edit(&mut expected, request);
            if expected != previous {
                writes += 2;
            }
            // Repeating an acknowledged edit must not wear either EEPROM copy.
            for _ in 0..2 {
                let ack = board.transact(&mut app, &request);
                proptest::prop_assert_eq!(&ack[5..7], &[0, 0x87]);
                proptest::prop_assert_eq!(&ack[7..], &expected);
                proptest::prop_assert_eq!(board.writes, writes);
            }
        }
        let mut restarted = App::new(&mut board);
        board.advance(&mut restarted, 12);
        let read = board.transact(&mut restarted, &[0x40]);
        proptest::prop_assert_eq!(&read[7..], &expected);
        proptest::prop_assert_eq!(board.writes, writes);
    }
}
