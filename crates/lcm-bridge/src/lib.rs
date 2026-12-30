//! BLE-to-UART bridge and buffered OTA sender VESC package for the HK32F030M LCM.
//!
//! Takes over the controller's external UART (`HW_UART_DEV`, `USART3` on
//! Floatwheel `ADV200`) at 115200 8N1 full-duplex while leaving the internal
//! nRF BLE link (`HW_UART_P_DEV`, `UART4`) untouched.
//!
//! Host commands over `COMM_CUSTOM_APP_DATA`:
//! - `0x01`: Bridge status + latest valid VESC frame from LCM
//! - `0x30` through `0x36` upload, verify, monitor, start, clear and arm firmware updates
//! - `0x40` through `0x43` read, edit, poll and cancel remote LCM settings.

#![no_std]
#![deny(warnings, clippy::pedantic)]
#![forbid(unsafe_code)]
#![forbid(unused_extern_crates)]
#![cfg_attr(
    not(test),
    deny(
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason,
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::mem_forget,
        clippy::missing_safety_doc,
        clippy::multiple_unsafe_ops_per_block,
        clippy::panic,
        clippy::todo,
        clippy::undocumented_unsafe_blocks,
        clippy::unimplemented,
        clippy::unreachable,
        clippy::unwrap_used
    )
)]

#[cfg(test)]
extern crate std;

mod embedded;
mod protocol;
/// Single-image RAM staging and firmware update UART page serving.
pub mod staging;
mod state;

use core::time::Duration;

use lcm_protocol::update;
use vescpkg_rs::prelude::*;
use vescpkg_rs::{AnalogPin, BaudRate, UartDuplexMode, UartSession};

pub use protocol::{
    CMD_SETTINGS_CANCEL, CMD_SETTINGS_GET, CMD_SETTINGS_POLL, CMD_SETTINGS_SET, CMD_STATUS,
    CMD_UPDATE_ARM, CMD_UPDATE_BEGIN, CMD_UPDATE_EMBEDDED, CMD_UPDATE_ENTER_OTA, CMD_UPDATE_PAGE,
    CMD_UPDATE_RESET, CMD_UPDATE_STATUS, MAX_CAPTURED_FRAME, MAX_REPLY_LEN, MAX_TX_CHUNK, OtaState,
    UartStatus, handle_command,
};
pub use state::BridgeState;
use state::{SELECTIVE_VALUES_MASK, TxAction};

const SELECTIVE_VALUES_REPLY_FRAME_LEN: usize = 25;
const FOOTPAD_ACTIVE_VOLTS: f32 = 1.5_f32;
const PARKED_MAX_ERPM: f32 = 10.0_f32;
const PARKED_MAX_CURRENT_AMPS: f32 = 1.0_f32;
const PARKED_MAX_DUTY_RATIO: f32 = 0.05_f32;

#[derive(Clone, Copy)]
struct SelectiveValuesSample {
    input_current_amps: f32,
    duty_ratio: f32,
    erpm: f32,
    input_volts: f32,
    battery_fraction: f32,
    fault_active: bool,
    fault_wire_code: u8,
}

fn encode_selective_values_reply_from(
    sample: SelectiveValuesSample,
    out: &mut [u8; MAX_TX_CHUNK],
) -> Option<usize> {
    if !sample.input_current_amps.is_finite()
        || !sample.duty_ratio.is_finite()
        || !sample.erpm.is_finite()
        || !sample.input_volts.is_finite()
    {
        return None;
    }
    let frame = out.get_mut(..SELECTIVE_VALUES_REPLY_FRAME_LEN)?;
    let body = frame.get_mut(2..22)?;
    let mut writer = vesc_protocol::buffer::BeWriter::new(body);
    writer
        .write_u8(vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE)
        .ok()?;
    writer.write_u32(SELECTIVE_VALUES_MASK).ok()?;
    writer
        .write_i32(vesc_protocol::buffer::saturating_round_f32_to_i32(
            sample.input_current_amps * 100.0_f32,
        ))
        .ok()?;
    writer
        .write_i16(vesc_protocol::buffer::saturating_round_f32_to_i16(
            sample.duty_ratio * 1000.0_f32,
        ))
        .ok()?;
    writer
        .write_i32(vesc_protocol::buffer::saturating_round_f32_to_i32(
            sample.erpm,
        ))
        .ok()?;
    writer
        .write_u16(vesc_protocol::buffer::saturating_round_f32_to_u16(
            sample.input_volts * 10.0_f32,
        ))
        .ok()?;
    let batt_permille = if sample.battery_fraction.is_finite()
        && (0.0_f32..=1.0_f32).contains(&sample.battery_fraction)
    {
        vesc_protocol::buffer::saturating_round_f32_to_u16(sample.battery_fraction * 1000.0_f32)
    } else {
        u16::MAX
    };
    writer.write_u16(batt_permille).ok()?;
    let wire_fault = if sample.fault_active && sample.fault_wire_code == 0 {
        1
    } else {
        sample.fault_wire_code
    };
    writer.write_u8(wire_fault).ok()?;
    if vesc_protocol::seal_short_frame(frame) {
        Some(SELECTIVE_VALUES_REPLY_FRAME_LEN)
    } else {
        None
    }
}

fn telemetry_sample(telemetry: vescpkg_rs::FirmwareMotorTelemetry) -> SelectiveValuesSample {
    let (fault_active, fault_code) = telemetry.firmware_fault().active_and_wire_code();
    SelectiveValuesSample {
        input_current_amps: telemetry.battery_current().as_amps(),
        duty_ratio: telemetry.duty_cycle().as_ratio(),
        erpm: telemetry.electrical_speed().as_revolutions_per_minute(),
        input_volts: telemetry.input_voltage().as_volts(),
        battery_fraction: telemetry.battery_level().as_fraction(),
        fault_active,
        fault_wire_code: fault_code.wire_code(),
    }
}

fn encode_selective_values_reply(
    telemetry: vescpkg_rs::FirmwareMotorTelemetry,
    out: &mut [u8; MAX_TX_CHUNK],
) -> Option<usize> {
    encode_selective_values_reply_from(telemetry_sample(telemetry), out)
}

fn decode_footpad_state(
    adc1_volts: Option<f32>,
    adc2_volts: Option<f32>,
) -> refloat_protocol::FootpadState {
    let (Some(left), Some(right)) = (adc1_volts, adc2_volts) else {
        return refloat_protocol::FootpadState::Both;
    };
    if !left.is_finite() || !right.is_finite() || left < 0.0_f32 || right < 0.0_f32 {
        return refloat_protocol::FootpadState::Both;
    }
    match (left >= FOOTPAD_ACTIVE_VOLTS, right >= FOOTPAD_ACTIVE_VOLTS) {
        (false, false) => refloat_protocol::FootpadState::None,
        (true, false) => refloat_protocol::FootpadState::Left,
        (false, true) => refloat_protocol::FootpadState::Right,
        (true, true) => refloat_protocol::FootpadState::Both,
    }
}

fn sample_footpads(gpio: vescpkg_rs::Gpio) -> refloat_protocol::FootpadState {
    let adc1 = gpio
        .sample_analog(AnalogPin::ADC1)
        .ok()
        .flatten()
        .map(vescpkg_rs::AdcVoltage::as_volts);
    let adc2 = gpio
        .sample_analog(AnalogPin::ADC2)
        .ok()
        .flatten()
        .map(vescpkg_rs::AdcVoltage::as_volts);
    decode_footpad_state(adc1, adc2)
}

fn encode_refloat_poll_reply_from(
    sample: SelectiveValuesSample,
    pads: refloat_protocol::FootpadState,
    out: &mut [u8; MAX_TX_CHUNK],
) -> Option<usize> {
    if !sample.input_current_amps.is_finite()
        || !sample.duty_ratio.is_finite()
        || !sample.erpm.is_finite()
        || !sample.input_volts.is_finite()
    {
        return None;
    }
    let decivolts = refloat_protocol::Decivolts::try_new(
        vesc_protocol::buffer::saturating_round_f32_to_u16(sample.input_volts * 10.0_f32),
    )?;
    let wire_fault = if sample.fault_active && sample.fault_wire_code == 0 {
        1
    } else {
        sample.fault_wire_code
    };
    let stationary = (-PARKED_MAX_ERPM..=PARKED_MAX_ERPM).contains(&sample.erpm)
        && (-PARKED_MAX_CURRENT_AMPS..=PARKED_MAX_CURRENT_AMPS)
            .contains(&sample.input_current_amps)
        && (-PARKED_MAX_DUTY_RATIO..=PARKED_MAX_DUTY_RATIO).contains(&sample.duty_ratio)
        && wire_fault == 0;
    let state = if stationary {
        refloat_protocol::RefloatState::FaultStartup
    } else {
        refloat_protocol::RefloatState::Startup
    };
    let flags = refloat_protocol::LcmFlags {
        state,
        footpad: pads,
        handtest: false,
    };
    let erpm = vesc_protocol::buffer::saturating_round_f32_to_i16(sample.erpm);
    let input_amps = vesc_protocol::buffer::saturating_round_f32_to_i16(sample.input_current_amps);
    let lcm_sample = refloat_protocol::LcmSample::try_new(
        flags,
        wire_fault,
        0,
        erpm,
        input_amps,
        decivolts,
        refloat_protocol::LcmExtension::None,
    )
    .ok()?;
    refloat_protocol::encode_lcm_poll_reply_frame_into(
        &refloat_protocol::LcmPollReply::Active(lcm_sample),
        out,
    )
    .ok()
}

fn encode_refloat_poll_reply(
    telemetry: vescpkg_rs::FirmwareMotorTelemetry,
    pads: refloat_protocol::FootpadState,
    out: &mut [u8; MAX_TX_CHUNK],
) -> Option<usize> {
    encode_refloat_poll_reply_from(telemetry_sample(telemetry), pads, out)
}

const UART_BAUD_RATE: u32 = 115_200;
const UART_RX_CHUNK_LEN: usize = 64;
const WORKER_STACK_BYTES: usize = 2_048;
const UNAVAILABLE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const UART_RETRY_POLLS: u8 = 20;
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(5);
const OTA_POLL_INTERVAL: Duration = Duration::from_millis(2);

/// Worker owning `HW_UART_DEV` (`USART3` on `ADV200`) at 115200 8N1.
pub struct LcmBridgeWorker {
    uart: Option<UartSession>,
    uart_retry_ticks: u8,
}

impl LcmBridgeWorker {
    fn read_uart_chunk(uart: &mut UartSession, out: &mut [u8; UART_RX_CHUNK_LEN]) -> usize {
        let mut count = 0_usize;
        for slot in out {
            match uart.read() {
                Ok(Some(byte)) => {
                    *slot = byte;
                    count = count.saturating_add(1);
                }
                Ok(None) | Err(_) => break,
            }
        }
        count
    }

    fn write_all_bounded(uart: &mut UartSession, bytes: &[u8]) -> usize {
        let mut total = 0_usize;
        for _ in 0..bytes.len() {
            let Some(remaining) = bytes.get(total..) else {
                break;
            };
            if remaining.is_empty() {
                break;
            }
            match uart.write(remaining) {
                Ok(0) | Err(_) => break,
                Ok(written) => {
                    total = total.saturating_add(written).min(bytes.len());
                    if total >= bytes.len() {
                        break;
                    }
                }
            }
        }
        total
    }
    fn dispatch_tx_action(
        uart: &mut UartSession,
        ctx: &mut ThreadContext<BridgeState>,
        action: TxAction,
        tx_buf: &mut [u8; MAX_TX_CHUNK],
    ) {
        match action {
            TxAction::SendPage { generation, page } => {
                if let Some(frame) = tx_buf.get(..update::RESPONSE_LEN) {
                    let written = Self::write_all_bounded(uart, frame);
                    if written > 0 {
                        let _ = ctx.with_state_mut(|state| {
                            state.record_update_sent(generation, page, written);
                        });
                    }
                }
            }
            TxAction::Raw { len } => {
                if let Some(bytes) = tx_buf.get(..usize::from(len.get())) {
                    let written = Self::write_all_bounded(uart, bytes);
                    if written > 0 {
                        let _ = ctx.with_state_mut(|state| {
                            state.record_tx_bytes(written);
                        });
                    }
                }
            }
            TxAction::SettingsRequest { seq, len } => {
                if let Some(bytes) = tx_buf.get(..usize::from(len.get())) {
                    let written = Self::write_all_bounded(uart, bytes);
                    if written > 0 {
                        let _ = ctx.with_state_mut(|state| {
                            state.record_settings_sent(seq, written);
                        });
                    }
                }
            }
            TxAction::ReplySelectiveValues => {
                if let Some(len) = encode_selective_values_reply(ctx.firmware().telemetry(), tx_buf)
                    && let Some(bytes) = tx_buf.get(..len)
                {
                    let written = Self::write_all_bounded(uart, bytes);
                    if written > 0 {
                        let _ = ctx.with_state_mut(|state| {
                            state.record_tx_bytes(written);
                        });
                    }
                }
            }
            TxAction::ReplyRefloatPoll => {
                let firmware = ctx.firmware();
                if let Some(len) = encode_refloat_poll_reply(
                    firmware.telemetry(),
                    sample_footpads(firmware.gpio()),
                    tx_buf,
                ) && let Some(bytes) = tx_buf.get(..len)
                {
                    let written = Self::write_all_bounded(uart, bytes);
                    if written > 0 {
                        let _ = ctx.with_state_mut(|state| {
                            state.record_tx_bytes(written);
                        });
                    }
                }
            }
            TxAction::None => {}
        }
    }
}

impl Worker for LcmBridgeWorker {
    type State = BridgeState;

    fn start(ctx: &mut ThreadContext<Self::State>) -> Option<Self> {
        let baud = BaudRate::try_new(UART_BAUD_RATE).ok()?;
        let (uart, status) = match ctx
            .firmware()
            .uart()
            .take_over(baud, UartDuplexMode::FullDuplex)
        {
            Ok(session) => (Some(session), UartStatus::Ready),
            Err(err) => (None, UartStatus::from_error(err)),
        };
        let _ = ctx.with_state_mut(|state| {
            state.set_uart_status(status);
        });
        Some(Self {
            uart,
            uart_retry_ticks: 0,
        })
    }

    fn step(&mut self, ctx: &mut ThreadContext<Self::State>) -> Option<Duration> {
        let Some(uart) = self.uart.as_mut() else {
            self.uart_retry_ticks = self.uart_retry_ticks.saturating_add(1);
            if self.uart_retry_ticks >= UART_RETRY_POLLS {
                self.uart_retry_ticks = 0;
                if let Ok(baud) = BaudRate::try_new(UART_BAUD_RATE) {
                    let status = match ctx
                        .firmware()
                        .uart()
                        .take_over(baud, UartDuplexMode::FullDuplex)
                    {
                        Ok(session) => {
                            self.uart = Some(session);
                            UartStatus::Ready
                        }
                        Err(err) => UartStatus::from_error(err),
                    };
                    let _ = ctx.with_state_mut(|state| {
                        state.set_uart_status(status);
                    });
                }
            }
            return Some(UNAVAILABLE_POLL_INTERVAL);
        };

        let mut rx_chunk = [0_u8; UART_RX_CHUNK_LEN];
        let rx_n = Self::read_uart_chunk(uart, &mut rx_chunk);
        let mut tx_buf = [0_u8; MAX_TX_CHUNK];

        let mut rx_offset = 0_usize;
        let rx_slice = rx_chunk.get(..rx_n).unwrap_or(&[]);
        while rx_offset < rx_n {
            let action = ctx.with_state_mut(|state| {
                state.process_rx_until_action(rx_slice, &mut rx_offset, &mut tx_buf)
            })?;
            Self::dispatch_tx_action(uart, ctx, action, &mut tx_buf);
        }

        let ota_active = ctx.with_state_mut(|state| {
            state.tick_settings();
            state.is_ota_active()
        })?;

        Some(if ota_active {
            OTA_POLL_INTERVAL
        } else {
            IDLE_POLL_INTERVAL
        })
    }
}

struct LcmBridgeAppData;

impl AppDataHandler for LcmBridgeAppData {
    type State = BridgeState;

    fn handle(
        context: &mut StatefulCallbackContext<'_, Self::State>,
        packet: AppDataPacket<'_>,
        reply: &mut AppDataReply<'_>,
    ) {
        let _ = reply.write_with_scratch::<MAX_REPLY_LEN>(|bytes| {
            context.with_state_mut(|state| handle_command(state, packet.as_bytes(), bytes))
        });
    }
}

/// VESC package entrypoint for the LCM BLE-to-UART bridge.
pub struct LcmBridgePackage;

impl VescPackage for LcmBridgePackage {
    type State = BridgeState;

    fn start(
        start: PackageStart<'_>,
    ) -> Result<StatefulPackageStart<'_, Self::State>, PackageStartError> {
        let mut started = start.install_runtime_state_in_place(BridgeState::init_in_place())?;
        started.spawn_threads([ThreadSpec::worker::<LcmBridgeWorker, WORKER_STACK_BYTES>(
            vescpkg_rs::thread_name!("LCM Update"),
        )])?;
        started.register_app_data::<LcmBridgeAppData>()?;
        Ok(started)
    }
}

vescpkg_rs::vesc_package!(
    LcmBridgePackage,
    state = BridgeState,
    app_data = LcmBridgeAppData,
    library
);

#[cfg(test)]
mod settings_roundtrip;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_state_fits_the_vesc_lisp_memory_pool_budget() {
        let size = core::mem::size_of::<BridgeState>();
        std::println!("BridgeState size: {size} bytes");
        assert!(size <= 20_480);
    }

    fn arm_update_via_commands(
        state: &mut BridgeState,
        image: &[u8; lcm_protocol::update::APP_SLOT_SIZE],
    ) {
        let mut reply = [0_u8; MAX_REPLY_LEN];
        assert_eq!(
            handle_command(state, &[CMD_UPDATE_BEGIN], &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_BEGIN, 0]);
        for page in 0..lcm_protocol::update::APP_PAGES_U8 {
            let mut packet = std::vec![CMD_UPDATE_PAGE, page];
            packet
                .extend_from_slice(&image[usize::from(page) * 128..(usize::from(page) + 1) * 128]);
            assert_eq!(handle_command(state, &packet, &mut reply), Some(2));
            assert_eq!(&reply[..2], &[CMD_UPDATE_PAGE, page]);
        }
        let mut arm = [CMD_UPDATE_ARM, 0, 0];
        arm[1..3].copy_from_slice(&lcm_protocol::crc(image).to_be_bytes());
        assert_eq!(handle_command(state, &arm, &mut reply), Some(2));
        assert_eq!(&reply[..2], &[CMD_UPDATE_ARM, 0]);
    }

    #[test]
    fn update_commands_upload_arm_status_enter_and_reset() {
        let mut state = BridgeState::new();
        let mut reply = [0_u8; MAX_REPLY_LEN];
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_ENTER_OTA, 1]);

        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
            Some(2)
        );
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_PAGE, 0], &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_PAGE, 0xfe]);
        let mut invalid_page = [0_u8; 130];
        invalid_page[0] = CMD_UPDATE_PAGE;
        invalid_page[1] = 108;
        assert_eq!(
            handle_command(&mut state, &invalid_page, &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_PAGE, 0xff]);

        let image = support::valid_image(9, 0x5a);
        arm_update_via_commands(&mut state, &image);
        // An armed session rejects a second upload until explicitly cleared.
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_BEGIN, 1]);
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_STATUS], &mut reply),
            Some(12)
        );
        assert_eq!(&reply[..4], &[CMD_UPDATE_STATUS, 2, 0, 0xff]);
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_RESET], &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_RESET, 0]);
        assert_eq!(state.update_snapshot().state, OtaState::Idle);

        // Querying embedded firmware info always returns a 6-byte frame;
        // arming reports either 0 (when built with embed-app) or 2 (no bundled image).
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_EMBEDDED], &mut reply),
            Some(6)
        );
        assert_eq!(reply[0], CMD_UPDATE_EMBEDDED);
        let has_embedded = reply[1];
        assert!(has_embedded <= 1);
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_EMBEDDED, 1], &mut reply),
            Some(2)
        );
        assert_eq!(
            &reply[..2],
            &[CMD_UPDATE_EMBEDDED, if has_embedded == 1 { 0 } else { 2 }]
        );
        if has_embedded == 1 {
            assert_eq!(state.update_snapshot().state, OtaState::Armed);
            // Second arm while active reports busy (1).
            assert_eq!(
                handle_command(&mut state, &[CMD_UPDATE_EMBEDDED, 1], &mut reply),
                Some(2)
            );
            assert_eq!(&reply[..2], &[CMD_UPDATE_EMBEDDED, 1]);
            assert_eq!(
                handle_command(&mut state, &[CMD_UPDATE_RESET], &mut reply),
                Some(2)
            );
        }
    }

    #[test]
    fn update_enter_ota_is_session_bound_and_cancelled_by_update_traffic() {
        let mut state = BridgeState::new();
        let mut reply = [0_u8; MAX_REPLY_LEN];
        arm_update_via_commands(&mut state, &support::valid_image(9, 0x5a));

        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_ENTER_OTA, 0]);
        let poll = vesc_protocol::telemetry::VALUES_REQUEST_FRAME;
        let mut tx = [0_u8; MAX_TX_CHUNK];
        let mut offset = 0;
        let action = state.process_rx_until_action(&poll, &mut offset, &mut tx);
        assert!(matches!(
            action,
            TxAction::Raw { len } if usize::from(len.get()) == lcm_protocol::update::ENTER_OTA_FRAME.len()
        ));
        assert_eq!(
            &tx[..lcm_protocol::update::ENTER_OTA_FRAME.len()],
            &lcm_protocol::update::ENTER_OTA_FRAME
        );

        // Re-queue ENTER_OTA, then observe a bootloader request: queued reboot must be cleared
        // so a subsequent app poll never gets a stale ENTER_OTA_FRAME.
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
            Some(2)
        );
        let mut req = [0_u8; update::REQUEST_LEN];
        req[2..7].copy_from_slice(&update::FRAME_PREFIX);
        req[8] = update::MANIFEST_PAGE_INDEX;
        req[9..13].copy_from_slice(&1_u32.to_le_bytes());
        assert!(seal_short_frame(&mut req));
        offset = 0;
        assert!(matches!(
            state.process_rx_until_action(&req, &mut offset, &mut tx,),
            TxAction::SendPage { .. }
        ));
        offset = 0;
        assert!(matches!(
            state.process_rx_until_action(&poll, &mut offset, &mut tx,),
            TxAction::None
        ));
    }
    use lcm_protocol::PAGE_SIZE;
    use vesc_protocol::seal_short_frame;
    use vescpkg_rs::testing::FirmwareTest;

    #[test]
    fn captures_valid_short_vesc_frame_and_reports_status() {
        let mut state = BridgeState::new();
        state.set_uart_status(UartStatus::Ready);
        let mut ota_reply = [0_u8; MAX_TX_CHUNK];
        let mut frame = [0_u8; 8];
        let frame_len = refloat_protocol::encode_lcm_poll_reply_frame_into(
            &refloat_protocol::LcmPollReply::Disabled,
            &mut frame,
        )
        .unwrap();
        assert_eq!(frame_len, frame.len());
        assert!(!state.push_rx_byte(0xff, &mut ota_reply));
        for b in frame {
            assert!(!state.push_rx_byte(b, &mut ota_reply));
        }

        let mut reply = [0_u8; MAX_REPLY_LEN];
        let len = handle_command(&mut state, &[CMD_STATUS], &mut reply).unwrap();
        assert_eq!(len, 15 + frame.len());
        assert_eq!(reply[0], CMD_STATUS);
        assert_eq!(reply[1], UartStatus::Ready as u8);
        assert_eq!(u32::from_le_bytes(reply[2..6].try_into().unwrap()), 9);
        assert_eq!(u32::from_le_bytes(reply[10..14].try_into().unwrap()), 1);
        assert_eq!(&reply[15..len], &frame);
    }

    #[test]
    fn runs_in_firmware_test_and_dispatches_update_commands() {
        let fw = FirmwareTest::new();
        let pkg = fw.start_package::<LcmBridgePackage>().unwrap();

        let status = pkg.dispatch_app_data(&[CMD_STATUS]).unwrap();
        assert_eq!(status.as_bytes().map(<[u8]>::len), Some(15));

        let reset = pkg.dispatch_app_data(&[CMD_UPDATE_RESET]).unwrap();
        assert_eq!(reset.as_bytes(), Some(&[CMD_UPDATE_RESET, 0][..]));
        assert!(pkg.stop());
    }

    #[test]
    fn golden_vector_for_status_with_stale_scratch() {
        let mut state = BridgeState::new();
        state.set_uart_status(UartStatus::Ready);
        let mut ota_reply = [0_u8; MAX_TX_CHUNK];
        let payload = [36_u8, 101, 24];
        let frame_crc = lcm_protocol::crc(&payload).to_be_bytes();
        let frame = [
            0x02,
            3,
            payload[0],
            payload[1],
            payload[2],
            frame_crc[0],
            frame_crc[1],
            0x03,
        ];
        for b in frame {
            assert!(!state.push_rx_byte(b, &mut ota_reply));
        }
        state.record_tx_bytes(0x12);

        // Helper always pre-fills scratch with 0xa5 to catch uninitialized bytes.
        let run = |s: &mut BridgeState, cmd: &[u8]| -> std::vec::Vec<u8> {
            let mut scratch = [0xa5_u8; MAX_REPLY_LEN];
            let len = handle_command(s, cmd, &mut scratch).expect("expected reply");
            scratch[..len].to_vec()
        };

        // 0x01 STATUS
        assert_eq!(
            run(&mut state, &[CMD_STATUS]),
            [
                CMD_STATUS,
                UartStatus::Ready.id(),
                8,
                0,
                0,
                0,
                0x12,
                0,
                0,
                0,
                1,
                0,
                0,
                0,
                8,
                frame[0],
                frame[1],
                frame[2],
                frame[3],
                frame[4],
                frame[5],
                frame[6],
                frame[7],
            ]
        );
    }

    #[test]
    fn short_reply_buffer_preflights_without_mutating_state() {
        let mut state = BridgeState::new();
        let mut reply = [0_u8; MAX_REPLY_LEN];
        let mut tiny1 = [0xa5_u8; 1];

        // OTA_BEGIN must not transition from Idle to Loading.
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut tiny1),
            None
        );
        assert_eq!(state.update_snapshot().state, OtaState::Idle);

        // OTA_STATUS requires 12 bytes.
        let mut tiny11 = [0xa5_u8; 11];
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_STATUS], &mut tiny11),
            None
        );

        // Start loading validly, fill 108 pages, then verify OTA_PAGE & OTA_ARM preflight.
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
            Some(2)
        );
        let img = support::valid_image(1, 0x5a);
        for page in 0..usize::from(update::APP_PAGES_U8) {
            let mut pkt = [0_u8; 2 + PAGE_SIZE];
            pkt[0] = CMD_UPDATE_PAGE;
            pkt[1] = u8::try_from(page).unwrap();
            pkt[2..].copy_from_slice(&img[page * PAGE_SIZE..(page + 1) * PAGE_SIZE]);
            if page == 0 {
                // Undersized reply rejects without accepting page 0.
                assert_eq!(handle_command(&mut state, &pkt, &mut tiny1), None);
                continue;
            }
            assert_eq!(handle_command(&mut state, &pkt, &mut reply), Some(2));
        }
        let mut arm = [0u8; 3];
        arm[0] = CMD_UPDATE_ARM;
        arm[1..].copy_from_slice(&lcm_protocol::crc(&img).to_be_bytes());
        // Page 0 was never accepted because its reply buffer was too small.
        assert_eq!(handle_command(&mut state, &arm, &mut reply), Some(2));
        assert_eq!(&reply[..2], &[CMD_UPDATE_ARM, 2]);

        // Now upload page 0 and verify OTA_ARM with 1-byte buffer does not arm.
        let mut pkt0 = [0_u8; 2 + PAGE_SIZE];
        pkt0[0] = CMD_UPDATE_PAGE;
        pkt0[1] = 0;
        pkt0[2..].copy_from_slice(&img[..PAGE_SIZE]);
        assert_eq!(handle_command(&mut state, &pkt0, &mut reply), Some(2));
        assert_eq!(handle_command(&mut state, &arm, &mut tiny1), None);
        assert_eq!(state.update_snapshot().state, OtaState::Loading);
    }

    #[test]
    fn firmware_test_preserves_none_reply_after_valid_reply() {
        let fw = FirmwareTest::new();
        let pkg = fw.start_package::<LcmBridgePackage>().unwrap();

        let status = pkg.dispatch_app_data(&[CMD_STATUS]).unwrap();
        assert_eq!(status.as_bytes().map(<[u8]>::len), Some(15));

        let unknown = pkg.dispatch_app_data(&[0x99]).unwrap();
        assert_eq!(unknown.as_bytes(), None);

        let ota = pkg.dispatch_app_data(&[CMD_UPDATE_STATUS]).unwrap();
        assert_eq!(ota.as_bytes().map(<[u8]>::len), Some(12));
        assert!(pkg.stop());
    }

    #[test]
    fn selective_values_poll_replies_with_telemetry_and_defers_to_enter_ota() {
        let mut state = BridgeState::new();
        let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
        let mut tx = [0_u8; MAX_TX_CHUNK];
        let mut offset = 0;
        assert_eq!(
            state.process_rx_until_action(&poll, &mut offset, &mut tx),
            TxAction::ReplySelectiveValues
        );

        let len = encode_selective_values_reply_from(
            SelectiveValuesSample {
                input_current_amps: 0.25,
                duty_ratio: 0.0,
                erpm: 0.0,
                input_volts: 54.6,
                battery_fraction: 0.72,
                fault_active: false,
                fault_wire_code: 0,
            },
            &mut tx,
        )
        .expect("finite telemetry encodes");
        assert_eq!(len, SELECTIVE_VALUES_REPLY_FRAME_LEN);
        let body = vesc_protocol::parse_short_frame(&tx[..len]).expect("valid short frame");
        assert_eq!(body.len(), 20);
        assert_eq!(
            body[0],
            vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE
        );
        assert_eq!(&body[1..5], &SELECTIVE_VALUES_MASK.to_be_bytes());
        assert_eq!(i32::from_be_bytes(body[5..9].try_into().unwrap()), 25);
        assert_eq!(i16::from_be_bytes(body[9..11].try_into().unwrap()), 0);
        assert_eq!(i32::from_be_bytes(body[11..15].try_into().unwrap()), 0);
        assert_eq!(u16::from_be_bytes(body[15..17].try_into().unwrap()), 546);
        assert_eq!(u16::from_be_bytes(body[17..19].try_into().unwrap()), 720);
        assert_eq!(body[19], 0);

        // Non-finite motor telemetry fails closed.
        assert_eq!(
            encode_selective_values_reply_from(
                SelectiveValuesSample {
                    input_current_amps: f32::NAN,
                    duty_ratio: 0.0,
                    erpm: 0.0,
                    input_volts: 54.6,
                    battery_fraction: 0.72,
                    fault_active: false,
                    fault_wire_code: 0,
                },
                &mut tx,
            ),
            None
        );

        // Queued ENTER_OTA takes priority over replying with telemetry.
        let mut reply = [0_u8; MAX_REPLY_LEN];
        arm_update_via_commands(&mut state, &support::valid_image(9, 0x5a));
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_ENTER_OTA], &mut reply),
            Some(2)
        );
        offset = 0;
        assert!(matches!(
            state.process_rx_until_action(&poll, &mut offset, &mut tx),
            TxAction::Raw { len } if usize::from(len.get()) == update::ENTER_OTA_FRAME.len()
        ));
    }

    #[test]
    fn decode_footpad_state_checks_thresholds_and_fails_closed() {
        use refloat_protocol::FootpadState;

        assert_eq!(
            decode_footpad_state(Some(0.1), Some(0.2)),
            FootpadState::None
        );
        assert_eq!(
            decode_footpad_state(Some(1.5), Some(0.2)),
            FootpadState::Left
        );
        assert_eq!(
            decode_footpad_state(Some(0.2), Some(2.8)),
            FootpadState::Right
        );
        assert_eq!(
            decode_footpad_state(Some(2.5), Some(2.5)),
            FootpadState::Both
        );
        assert_eq!(decode_footpad_state(None, Some(0.0)), FootpadState::Both);
        assert_eq!(
            decode_footpad_state(Some(f32::NAN), Some(0.0)),
            FootpadState::Both
        );
        assert_eq!(
            decode_footpad_state(Some(-0.1), Some(0.0)),
            FootpadState::Both
        );
    }

    #[test]
    fn refloat_poll_reply_encodes_live_telemetry_and_fails_closed_on_motion_or_fault() {
        use refloat_protocol::{FootpadState, LcmPollReply, RefloatState};

        let mut state = BridgeState::new();
        let mut tx = [0_u8; MAX_TX_CHUNK];
        let mut offset = 0;
        assert_eq!(
            state.process_rx_until_action(
                &lcm_core::UNIVERSAL_LCM_POLL_FRAME,
                &mut offset,
                &mut tx
            ),
            TxAction::ReplyRefloatPoll
        );

        let parked = SelectiveValuesSample {
            input_current_amps: 0.2,
            duty_ratio: 0.0,
            erpm: 0.0,
            input_volts: 62.6,
            battery_fraction: 0.72,
            fault_active: false,
            fault_wire_code: 0,
        };
        let decode_active = |sample: SelectiveValuesSample, pads: FootpadState| {
            let mut buf = [0_u8; MAX_TX_CHUNK];
            let len = encode_refloat_poll_reply_from(sample, pads, &mut buf)?;
            let body = vesc_protocol::parse_short_frame(&buf[..len])?;
            match refloat_protocol::decode_lcm_poll_payload(body).ok()? {
                LcmPollReply::Active(s) => Some((
                    s.flags().state,
                    s.flags().footpad,
                    s.flags().handtest,
                    s.decivolts(),
                    s.erpm(),
                    s.input_amps(),
                    s.fault(),
                )),
                LcmPollReply::Disabled => None,
            }
        };

        assert_eq!(
            decode_active(parked, FootpadState::None),
            Some((
                RefloatState::FaultStartup,
                FootpadState::None,
                false,
                626,
                0,
                0,
                0
            ))
        );
        assert_eq!(
            decode_active(
                SelectiveValuesSample {
                    erpm: 150.0,
                    ..parked
                },
                FootpadState::None
            )
            .map(|s| s.0),
            Some(RefloatState::Startup)
        );
        assert_eq!(
            decode_active(
                SelectiveValuesSample {
                    fault_active: true,
                    fault_wire_code: 0,
                    ..parked
                },
                FootpadState::None,
            )
            .map(|s| (s.0, s.6)),
            Some((RefloatState::Startup, 1))
        );
        assert_eq!(
            decode_active(
                SelectiveValuesSample {
                    input_volts: 0.0,
                    ..parked
                },
                FootpadState::None
            ),
            None
        );
        assert_eq!(
            decode_active(
                SelectiveValuesSample {
                    erpm: f32::NAN,
                    ..parked
                },
                FootpadState::None
            ),
            None
        );
    }

    fn default_settings_snapshot() -> lcm_protocol::settings::SettingsSnapshot {
        use lcm_protocol::settings;
        settings::SettingsSnapshot {
            guard_flags: settings::GUARD_CAN_WRITE
                | settings::GUARD_TELEMETRY_FRESH
                | settings::GUARD_STATIONARY
                | settings::GUARD_PREFS_SAVED,
            pref_flags: settings::PREF_BEEP
                | settings::PREF_HEADLIGHTS
                | settings::PREF_STATUS_LEDS
                | settings::PREF_DUTY_ALERTS
                | settings::PREF_IDLE_TIMEOUT,
            headlight_preset: 0,
            headlight_brightness: 100,
            idle_effect: 2,
            ride_effect: 5,
            duty_alert_pct: 70,
            personal_color_hue: 142,
        }
    }

    #[test]
    fn settings_roundtrip_stale_drop_cancel_and_mutual_exclusion() {
        use lcm_protocol::settings;

        let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
        let mut state = BridgeState::new();
        let mut reply = [0_u8; MAX_REPLY_LEN];
        let mut tx = [0_u8; MAX_TX_CHUNK];
        let snap = default_settings_snapshot();

        // UART not ready rejects settings requests; SET before GET returns NotRead (4).
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
            Some(3)
        );
        assert_eq!(&reply[..3], &[CMD_SETTINGS_GET, 3, 0]);
        state.set_uart_status(UartStatus::Ready);
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_SET, 5, 0], &mut reply),
            Some(3)
        );
        assert_eq!(&reply[..3], &[CMD_SETTINGS_SET, 4, 0]);

        // Queue GET and confirm mutual exclusion with firmware updates.
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
            Some(3)
        );
        let seq = reply[2];
        assert_eq!(reply[1], 0);
        assert_ne!(seq, 0);
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
            Some(3)
        );
        assert_eq!(reply[1], 2);
        assert_eq!(
            handle_command(&mut state, &[CMD_UPDATE_BEGIN], &mut reply),
            Some(2)
        );
        assert_eq!(&reply[..2], &[CMD_UPDATE_BEGIN, 1]);

        let mut offset = 0;
        let TxAction::SettingsRequest { seq: tx_seq, len } =
            state.process_rx_until_action(&poll, &mut offset, &mut tx)
        else {
            panic!("expected SettingsRequest");
        };
        assert_eq!(tx_seq, seq);
        assert_eq!(usize::from(len.get()), settings::REQUEST_FRAME_LEN);
        state.record_settings_sent(tx_seq, settings::REQUEST_FRAME_LEN);

        // Stale sequence reply is dropped while still answering cmd 51 telemetry.
        let mut resp = [0_u8; settings::RESPONSE_FRAME_LEN];
        assert!(settings::encode_response_into(
            settings::SettingsResponse {
                seq: seq.wrapping_add(1),
                status: settings::SettingsStatus::Ok,
                snapshot: snap,
            },
            &mut resp
        ));
        offset = 0;
        assert_eq!(
            state.process_rx_until_action(&resp, &mut offset, &mut tx),
            TxAction::ReplySelectiveValues
        );
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
            Some(14)
        );
        assert_eq!((reply[1], reply[4]), (2, 0));

        // Matching reply completes GET.
        assert!(settings::encode_response_into(
            settings::SettingsResponse {
                seq,
                status: settings::SettingsStatus::Ok,
                snapshot: snap,
            },
            &mut resp
        ));
        offset = 0;
        assert_eq!(
            state.process_rx_until_action(&resp, &mut offset, &mut tx),
            TxAction::ReplySelectiveValues
        );
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
            Some(14)
        );
        assert_eq!((reply[1], reply[2], reply[4], reply[5]), (3, seq, 1, 0));
        assert_eq!((reply[10], reply[11], reply[13]), (2, 5, 142));
    }

    #[test]
    fn settings_cancel_invalid_and_ota_exclusion() {
        use lcm_protocol::settings;

        let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
        let mut state = BridgeState::new();
        let mut reply = [0_u8; MAX_REPLY_LEN];
        let mut tx = [0_u8; MAX_TX_CHUNK];
        let snap = default_settings_snapshot();
        state.set_uart_status(UartStatus::Ready);

        // Prime a real snapshot first.
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
            Some(3)
        );
        let seq = reply[2];
        let mut offset = 0;
        let _ = state.process_rx_until_action(&poll, &mut offset, &mut tx);
        state.record_settings_sent(seq, settings::REQUEST_FRAME_LEN);
        let mut resp = [0_u8; settings::RESPONSE_FRAME_LEN];
        assert!(settings::encode_response_into(
            settings::SettingsResponse {
                seq,
                status: settings::SettingsStatus::Ok,
                snapshot: snap,
            },
            &mut resp
        ));
        offset = 0;
        let _ = state.process_rx_until_action(&resp, &mut offset, &mut tx);

        // Invalid SET rejected (5), including Get via SET and out-of-range bar preview.
        for bad in [
            [CMD_SETTINGS_SET, 3, 75],
            [CMD_SETTINGS_SET, 0, 0],
            [CMD_SETTINGS_SET, 2, 0x80 | settings::EFFECT_COUNT],
        ] {
            assert_eq!(handle_command(&mut state, &bad, &mut reply), Some(3));
            assert_eq!(reply[1], 5);
        }
        // New preview and personal-color commands queue cleanly.
        for valid in [
            [CMD_SETTINGS_SET, 2, 0x80 | 4],
            [CMD_SETTINGS_SET, 2, 0xff],
            [CMD_SETTINGS_SET, 7, 180],
            [CMD_SETTINGS_SET, 8, 90],
        ] {
            assert_eq!(handle_command(&mut state, &valid, &mut reply), Some(3));
            assert_eq!(reply[1], 0);
            assert_eq!(
                handle_command(&mut state, &[CMD_SETTINGS_CANCEL], &mut reply),
                Some(2)
            );
        }
        // Cancel invalidates in-flight seq.
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_SET, 1, 3], &mut reply),
            Some(3)
        );
        let cancelled_seq = reply[2];
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_CANCEL], &mut reply),
            Some(2)
        );
        assert!(settings::encode_response_into(
            settings::SettingsResponse {
                seq: cancelled_seq,
                status: settings::SettingsStatus::Ok,
                snapshot: settings::SettingsSnapshot {
                    headlight_preset: 3,
                    headlight_brightness: 15,
                    ..snap
                },
            },
            &mut resp
        ));
        offset = 0;
        assert_eq!(
            state.process_rx_until_action(&resp, &mut offset, &mut tx),
            TxAction::ReplySelectiveValues
        );
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
            Some(14)
        );
        assert_eq!((reply[1], reply[8]), (0, 0));

        // Armed OTA rejects settings requests.
        arm_update_via_commands(&mut state, &support::valid_image(9, 0x5a));
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
            Some(3)
        );
        assert_eq!(reply[1], 1);
    }

    #[test]
    fn settings_detects_timeout_and_unsupported_firmware() {
        use lcm_protocol::settings;

        let poll = [0x02_u8, 0x05, 51, 0x00, 0x01, 0x01, 0xb8, 0xc0, 0xee, 0x03];
        let mut reply = [0_u8; MAX_REPLY_LEN];
        let mut tx = [0_u8; MAX_TX_CHUNK];

        // Fresh bridge with app polls flowing but no 0xfc reply retries once before Unsupported (5).
        let mut old_fw = BridgeState::new();
        old_fw.set_uart_status(UartStatus::Ready);
        assert_eq!(
            handle_command(&mut old_fw, &[CMD_SETTINGS_GET], &mut reply),
            Some(3)
        );
        let old_seq = reply[2];
        let mut offset = 0;
        let _ = old_fw.process_rx_until_action(&poll, &mut offset, &mut tx);
        old_fw.record_settings_sent(old_seq, settings::REQUEST_FRAME_LEN);
        for _ in 0..6 {
            offset = 0;
            assert_eq!(
                old_fw.process_rx_until_action(&poll, &mut offset, &mut tx),
                TxAction::ReplySelectiveValues
            );
        }
        assert_eq!(
            handle_command(&mut old_fw, &[CMD_SETTINGS_POLL], &mut reply),
            Some(14)
        );
        assert_eq!(reply[1], 1);
        let retry_seq = reply[2];
        assert_eq!(retry_seq, old_seq);

        offset = 0;
        let TxAction::SettingsRequest { seq: tx_seq, len } =
            old_fw.process_rx_until_action(&poll, &mut offset, &mut tx)
        else {
            panic!("expected retried SettingsRequest");
        };
        assert_eq!(tx_seq, retry_seq);
        assert_eq!(usize::from(len.get()), settings::REQUEST_FRAME_LEN);
        old_fw.record_settings_sent(retry_seq, settings::REQUEST_FRAME_LEN);
        for _ in 0..6 {
            offset = 0;
            assert_eq!(
                old_fw.process_rx_until_action(&poll, &mut offset, &mut tx),
                TxAction::ReplySelectiveValues
            );
        }
        assert_eq!(
            handle_command(&mut old_fw, &[CMD_SETTINGS_POLL], &mut reply),
            Some(14)
        );
        assert_eq!(reply[1], 5);

        // Supported firmware that stops replying -> Timeout (4).
        let mut state = BridgeState::new();
        state.set_uart_status(UartStatus::Ready);
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
            Some(3)
        );
        let seq = reply[2];
        offset = 0;
        let _ = state.process_rx_until_action(&poll, &mut offset, &mut tx);
        state.record_settings_sent(seq, settings::REQUEST_FRAME_LEN);
        let mut resp = [0_u8; settings::RESPONSE_FRAME_LEN];
        assert!(settings::encode_response_into(
            settings::SettingsResponse {
                seq,
                status: settings::SettingsStatus::Ok,
                snapshot: default_settings_snapshot(),
            },
            &mut resp
        ));
        offset = 0;
        let _ = state.process_rx_until_action(&resp, &mut offset, &mut tx);

        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_GET], &mut reply),
            Some(3)
        );
        let timeout_seq = reply[2];
        offset = 0;
        let _ = state.process_rx_until_action(&poll, &mut offset, &mut tx);
        state.record_settings_sent(timeout_seq, settings::REQUEST_FRAME_LEN);
        for _ in 0..600 {
            state.tick_settings();
        }
        assert_eq!(
            handle_command(&mut state, &[CMD_SETTINGS_POLL], &mut reply),
            Some(14)
        );
        assert_eq!(reply[1], 4);
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
