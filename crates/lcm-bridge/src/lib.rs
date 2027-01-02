//! BLE-to-UART bridge and buffered OTA sender VESC package for the HK32F030M LCM.
//!
//! Takes over the controller's external UART (`HW_UART_DEV`, `USART3` on
//! Floatwheel `ADV200`) at 115200 8N1 full-duplex while leaving the internal
//! nRF BLE link (`HW_UART_P_DEV`, `UART4`) untouched.
//!
//! Host commands over `COMM_CUSTOM_APP_DATA`:
//! - `0x01`: Bridge status + latest valid VESC frame from LCM
//! - `0x02`: Compact startup status, embedded version, liveness age, and optional auto-read
//! - `0x30` through `0x36` upload, verify, monitor, start, clear and arm firmware updates
//! - `0x40` through `0x43` read, edit, poll and cancel remote LCM settings.
//! - `0x44`: session-scoped UI state and intents for the current QML package.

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
mod ui_session;

use core::time::Duration;

use lcm_protocol::{settings, update};
use vescpkg_rs::prelude::*;
use vescpkg_rs::sync::PackageMutex;
use vescpkg_rs::{
    AnalogPin, AppDataReplyBuffer, AppDataReplyError, BaudRate, UartDuplexMode, UartError,
    UartSession,
};

pub use protocol::{
    CMD_HELLO, CMD_SETTINGS_CANCEL, CMD_SETTINGS_GET, CMD_SETTINGS_POLL, CMD_SETTINGS_SET,
    CMD_STATUS, CMD_UI_SESSION, CMD_UPDATE_ARM, CMD_UPDATE_BEGIN, CMD_UPDATE_EMBEDDED,
    CMD_UPDATE_ENTER_OTA, CMD_UPDATE_PAGE, CMD_UPDATE_RESET, CMD_UPDATE_STATUS, FrameKind,
    LIVE_FRAME_MAX_AGE_MS, MAX_CAPTURED_FRAME, MAX_REPLY_LEN, MAX_TX_CHUNK, OtaState, UartStatus,
    handle_command,
};
pub use state::BridgeState;
use state::TxAction;

const FOOTPAD_ACTIVE_VOLTS: f32 = 1.5_f32;
const _: () = assert!(
    vesc_protocol::telemetry::VALUES_SETUP_LCM_FRAME_LEN > 6
        && vesc_protocol::telemetry::VALUES_SETUP_LCM_FRAME_LEN <= 260
);

#[expect(
    clippy::expect_used,
    reason = "MAX_TX_CHUNK is statically larger than the fixed telemetry frame"
)]
fn encode_selective_values_reply(
    telemetry: vescpkg_rs::FirmwareMotorTelemetry,
    out: &mut [u8; MAX_TX_CHUNK],
) -> Option<usize> {
    let snap = telemetry.poll_snapshot();
    let sample = vesc_protocol::telemetry::SelectiveValuesLcm::try_from_telemetry_f32(
        snap.input_current_amps,
        snap.duty_ratio,
        snap.erpm,
        snap.input_volts,
        snap.battery_fraction,
        snap.fault_active,
        snap.fault_wire_code,
    )?;
    let (frame, _) = out
        .split_first_chunk_mut::<{ vesc_protocol::telemetry::VALUES_SETUP_LCM_FRAME_LEN }>()
        .expect("fixed telemetry frame fits TX buffer");
    let (_, rest) = frame.split_at_mut(2);
    let (payload, _) = rest.split_at_mut(vesc_protocol::telemetry::VALUES_SETUP_LCM_PAYLOAD_LEN);
    payload.copy_from_slice(&sample.encode());
    let _ = vesc_protocol::seal_short_frame(frame);
    Some(vesc_protocol::telemetry::VALUES_SETUP_LCM_FRAME_LEN)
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
    refloat_protocol::FootpadState::from_adc(adc1, adc2, FOOTPAD_ACTIVE_VOLTS)
}

fn motor_sample(telemetry: vescpkg_rs::FirmwareMotorTelemetry) -> refloat_protocol::LcmMotorSample {
    let snap = telemetry.poll_snapshot();
    refloat_protocol::LcmMotorSample {
        input_current_amps: snap.input_current_amps,
        duty_ratio: snap.duty_ratio,
        erpm: snap.erpm,
        input_volts: snap.input_volts,
        fault_active: snap.fault_active,
        fault_wire_code: snap.fault_wire_code,
    }
}

fn encode_refloat_poll_reply(
    telemetry: vescpkg_rs::FirmwareMotorTelemetry,
    pads: refloat_protocol::FootpadState,
    out: &mut [u8; MAX_TX_CHUNK],
) -> Option<usize> {
    let reply = motor_sample(telemetry)
        .try_to_poll_reply(pads, refloat_protocol::LcmStationaryThresholds::DEFAULT)?;
    refloat_protocol::encode_lcm_poll_reply_frame_into(&reply, out).ok()
}

const UART_BAUD_RATE: u32 = 115_200;
const UART_BAUD: BaudRate = BaudRate::new(core::num::NonZeroU32::new(UART_BAUD_RATE).unwrap());
const UART_RX_CHUNK_LEN: usize = 64;
const WORKER_STACK_BYTES: usize = 2_048;
const UNAVAILABLE_POLL_INTERVAL_MS: u16 = 50;
const UNAVAILABLE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const UART_RETRY_POLLS: u8 = 20;
const UART_ERROR_THRESHOLD: u8 = 3;
const IDLE_POLL_INTERVAL_MS: u16 = 5;
const OTA_POLL_INTERVAL_MS: u16 = 2;

/// Tracks consecutive non-fatal UART I/O errors per direction so a transient
/// glitch does not drop the link, while persistent read or write failures
/// transition back to [`Link::Acquiring`].
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct UartHealth {
    rx_errors: u8,
    tx_errors: u8,
}

impl UartHealth {
    const fn new() -> Self {
        Self {
            rx_errors: 0,
            tx_errors: 0,
        }
    }

    fn record_error(streak: &mut u8, err: UartError) -> Option<UartStatus> {
        if err == UartError::Unavailable {
            *streak = 0;
            return Some(UartStatus::from_error(err));
        }
        *streak = streak.saturating_add(1);
        if *streak >= UART_ERROR_THRESHOLD {
            *streak = 0;
            Some(UartStatus::from_error(err))
        } else {
            None
        }
    }

    fn record_read(&mut self, err: Option<UartError>) -> Option<UartStatus> {
        if let Some(err) = err {
            Self::record_error(&mut self.rx_errors, err)
        } else {
            self.rx_errors = 0;
            None
        }
    }

    fn record_write(&mut self, written: u16, err: Option<UartError>) -> Option<UartStatus> {
        if let Some(err) = err {
            Self::record_error(&mut self.tx_errors, err)
        } else {
            if written > 0 {
                self.tx_errors = 0;
            }
            None
        }
    }
}

/// Worker owning `HW_UART_DEV` (`USART3` on `ADV200`) at 115200 8N1.
enum Link {
    Acquiring {
        retry_ticks: u8,
    },
    Ready {
        uart: UartSession,
        health: UartHealth,
    },
}

/// Background worker driving UART acquisition, RX/TX framing, and OTA/settings forwarding.
pub struct LcmBridgeWorker {
    link: Link,
    rx_buf: [u8; UART_RX_CHUNK_LEN],
    tx_buf: [u8; MAX_TX_CHUNK],
    last_sleep_ms: u16,
}

impl LcmBridgeWorker {
    fn read_uart_chunk_with(
        mut read_byte: impl FnMut() -> Result<Option<u8>, UartError>,
        out: &mut [u8; UART_RX_CHUNK_LEN],
    ) -> (usize, Option<UartError>) {
        let mut count = 0_usize;
        for slot in out {
            match read_byte() {
                Ok(Some(byte)) => {
                    *slot = byte;
                    count = count.saturating_add(1);
                }
                Ok(None) => return (count, None),
                Err(err) => return (count, Some(err)),
            }
        }
        (count, None)
    }

    fn read_uart_chunk(
        uart: &mut UartSession,
        out: &mut [u8; UART_RX_CHUNK_LEN],
    ) -> (usize, Option<UartError>) {
        Self::read_uart_chunk_with(|| uart.read(), out)
    }

    fn write_all_bounded_with(
        mut write_slice: impl FnMut(&[u8]) -> Result<usize, UartError>,
        bytes: &[u8],
    ) -> (u16, Option<UartError>) {
        let mut total = 0_usize;
        let mut err = None;
        while total < bytes.len() {
            let Some(remaining) = bytes.get(total..) else {
                break;
            };
            match write_slice(remaining) {
                Ok(0) => break,
                Ok(written) => {
                    total = total.saturating_add(written).min(bytes.len());
                }
                Err(write_err) => {
                    err = Some(write_err);
                    break;
                }
            }
        }
        (u16::try_from(total).unwrap_or_default(), err)
    }

    fn write_all_bounded(uart: &mut UartSession, bytes: &[u8]) -> (u16, Option<UartError>) {
        Self::write_all_bounded_with(|remaining| uart.write(remaining), bytes)
    }

    fn record_tx_bytes(shared: &PackageMutex<BridgeState>, io: &mut FirmwareEffects, written: u16) {
        if written > 0 {
            shared.with_lock(io, |state| state.record_tx_bytes(written));
        }
    }

    fn dispatch_tx_action(
        uart: &mut UartSession,
        health: &mut UartHealth,
        shared: &PackageMutex<BridgeState>,
        fw: Firmware,
        io: &mut FirmwareEffects,
        action: TxAction,
        tx_buf: &mut [u8; MAX_TX_CHUNK],
    ) -> Option<UartStatus> {
        let (written, err) = match action {
            TxAction::SendPage { generation, page } => {
                let (written, err) = Self::write_all_bounded(uart, tx_buf);
                if written > 0 {
                    shared.with_lock(io, |state| {
                        state.record_update_sent(generation, page, written);
                    });
                }
                (written, err)
            }
            TxAction::EnterOta => {
                let (written, err) =
                    Self::write_all_bounded(uart, update::ENTER_OTA_FRAME.as_slice());
                Self::record_tx_bytes(shared, io, written);
                (written, err)
            }
            TxAction::SettingsRequest { seq } => {
                let (written, err) =
                    Self::write_all_bounded(uart, &tx_buf[..settings::REQUEST_FRAME_LEN]);
                if written > 0 {
                    shared.with_lock(io, |state| state.record_settings_sent(seq, written));
                }
                (written, err)
            }
            TxAction::ReplySelectiveValues => {
                let len = encode_selective_values_reply(fw.telemetry(), tx_buf)?;
                let bytes = tx_buf.get(..len).unwrap_or(&[]);
                let (written, err) = Self::write_all_bounded(uart, bytes);
                Self::record_tx_bytes(shared, io, written);
                (written, err)
            }
            TxAction::ReplyRefloatPoll => {
                let len =
                    encode_refloat_poll_reply(fw.telemetry(), sample_footpads(fw.gpio()), tx_buf)?;
                let bytes = tx_buf.get(..len).unwrap_or(&[]);
                let (written, err) = Self::write_all_bounded(uart, bytes);
                Self::record_tx_bytes(shared, io, written);
                (written, err)
            }
            TxAction::None => return None,
        };
        health.record_write(written, err)
    }
}

impl Worker<PackageMutex<BridgeState>> for LcmBridgeWorker {
    type Seed = ();

    fn start(
        shared: &PackageMutex<BridgeState>,
        (): Self::Seed,
        fw: &Firmware,
        io: &mut FirmwareEffects,
    ) -> Option<Self> {
        let (link, status) = match fw.uart().take_over(UART_BAUD, UartDuplexMode::FullDuplex) {
            Ok(session) => (
                Link::Ready {
                    uart: session,
                    health: UartHealth::new(),
                },
                UartStatus::Ready,
            ),
            Err(err) => (
                Link::Acquiring { retry_ticks: 0 },
                UartStatus::from_error(err),
            ),
        };
        shared.with_lock(io, |state| {
            state.set_uart_status(status);
        });
        Some(Self {
            link,
            rx_buf: [0; UART_RX_CHUNK_LEN],
            tx_buf: [0; MAX_TX_CHUNK],
            last_sleep_ms: 0,
        })
    }

    fn step(
        &mut self,
        shared: &PackageMutex<BridgeState>,
        fw: &Firmware,
        io: &mut FirmwareEffects,
    ) -> Option<Duration> {
        let elapsed_ms = self.last_sleep_ms;
        let retry_link = match &mut self.link {
            Link::Acquiring { retry_ticks } => {
                *retry_ticks = retry_ticks.saturating_add(1);
                if *retry_ticks >= UART_RETRY_POLLS {
                    *retry_ticks = 0;
                    Some(true)
                } else {
                    Some(false)
                }
            }
            Link::Ready { .. } => None,
        };
        if let Some(retry_now) = retry_link {
            let new_status = if retry_now {
                Some(
                    match fw.uart().take_over(UART_BAUD, UartDuplexMode::FullDuplex) {
                        Ok(session) => {
                            self.link = Link::Ready {
                                uart: session,
                                health: UartHealth::new(),
                            };
                            UartStatus::Ready
                        }
                        Err(err) => UartStatus::from_error(err),
                    },
                )
            } else {
                None
            };
            shared.with_lock(io, |state| {
                state.advance_rx_age_ms(elapsed_ms);
                state.tick_settings();
                state.tick_ui(elapsed_ms);
                if let Some(status) = new_status {
                    state.set_uart_status(status);
                }
            });
            self.last_sleep_ms = UNAVAILABLE_POLL_INTERVAL_MS;
            return Some(UNAVAILABLE_POLL_INTERVAL);
        }

        let Link::Ready { uart, health } = &mut self.link else {
            return Some(UNAVAILABLE_POLL_INTERVAL);
        };

        let (rx_n, rx_err) = Self::read_uart_chunk(uart, &mut self.rx_buf);
        let mut drop_status = health.record_read(rx_err);
        if let Some(status) = drop_status {
            shared.with_lock(io, |state| {
                state.advance_rx_age_ms(elapsed_ms);
                state.tick_settings();
                state.tick_ui(elapsed_ms);
                state.set_uart_status(status);
            });
            self.link = Link::Acquiring { retry_ticks: 0 };
            self.last_sleep_ms = UNAVAILABLE_POLL_INTERVAL_MS;
            return Some(UNAVAILABLE_POLL_INTERVAL);
        }

        let mut rx_offset = 0_usize;
        let rx_slice = self.rx_buf.get(..rx_n).unwrap_or(&[]);
        shared.with_lock(io, |state| state.advance_rx_age_ms(elapsed_ms));
        while rx_offset < rx_n {
            let action = shared.with_lock(io, |state| {
                state.process_rx_until_action(rx_slice, &mut rx_offset, &mut self.tx_buf)
            });
            if let Some(status) =
                Self::dispatch_tx_action(uart, health, shared, *fw, io, action, &mut self.tx_buf)
            {
                drop_status = Some(status);
                break;
            }
        }

        let ota_active = shared.with_lock(io, |state| {
            state.tick_settings();
            state.tick_ui(elapsed_ms);
            if let Some(status) = drop_status {
                state.set_uart_status(status);
            }
            state.is_ota_active()
        });

        if drop_status.is_some() {
            self.link = Link::Acquiring { retry_ticks: 0 };
            self.last_sleep_ms = UNAVAILABLE_POLL_INTERVAL_MS;
            return Some(UNAVAILABLE_POLL_INTERVAL);
        }

        let next_ms = if ota_active {
            OTA_POLL_INTERVAL_MS
        } else {
            IDLE_POLL_INTERVAL_MS
        };
        self.last_sleep_ms = next_ms;
        Some(Duration::from_millis(u64::from(next_ms)))
    }
}

/// App-data callback handler for the LCM bridge package.
pub struct LcmBridgeAppData;

impl AppDataHandler<PackageMutex<BridgeState>> for LcmBridgeAppData {
    fn handle(
        &mut self,
        shared: &PackageMutex<BridgeState>,
        packet: AppDataPacket<'_>,
        reply: &mut AppDataReply<'_>,
        _fw: &Firmware,
        io: &mut FirmwareEffects,
    ) {
        let _ = reply.write_with_scratch(|bytes| {
            shared
                .with_lock(io, |state| handle_command(state, packet.as_bytes(), bytes))
                .ok_or(AppDataReplyError::SliceOutOfBounds)
        });
    }
}

/// VESC package entrypoint for the LCM BLE-to-UART bridge.
pub struct LcmBridgePackage;

impl VescPackage for LcmBridgePackage {
    type Shared = PackageMutex<BridgeState>;
    type Imu = ();
    type AppData = LcmBridgeAppData;
    type AppDataReply = AppDataReplyBuffer<MAX_REPLY_LEN>;
    type CustomConfig = ();
    type StartTokens = ();

    fn init_payload(
        payload: &mut PayloadInit<'_, Self>,
        _fw: &Firmware,
        _io: &mut FirmwareEffects,
    ) -> Result<Self::StartTokens, PackageStartError> {
        payload.init_shared_in_place(PackageMutex::init_in_place(BridgeState::init_in_place()));
        payload.write_app_data(LcmBridgeAppData);
        Ok(())
    }

    fn start(
        ctx: &mut PackageStartContext<'_, Self>,
        (): Self::StartTokens,
    ) -> Result<(), PackageStartError> {
        ctx.spawn_worker::<LcmBridgeWorker, WORKER_STACK_BYTES>(
            vescpkg_rs::thread_name!("LCM Update"),
            (),
        )
    }
}

vescpkg_rs::vesc_package!(LcmBridgePackage, library);

#[cfg(test)]
mod settings_roundtrip;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests;
