//! Wire protocol types, BLE command parser, reply encoder, and UART recovery codec.

use vesc_protocol::{LeReader, LeWriter, wire_enum};
use vescpkg_rs::UartError;

use crate::state::{BridgeState, Stage0Snapshot, StatusSnapshot};

/// Command ID: read bridge status and the latest valid VESC frame seen from the LCM.
pub const CMD_STATUS: u8 = 0x01;
/// Command ID: queue raw bytes for transmission to the LCM over UART.
pub const CMD_SEND_RAW: u8 = 0x02;
/// Command ID: drain unread raw bytes received from the LCM over UART.
pub const CMD_DRAIN_RX: u8 = 0x03;
/// Command ID: reset counters and clear buffered RX/TX bytes.
pub const CMD_RESET: u8 = 0x04;
/// Begin loading a Rev 3 single-slot image.
pub const CMD_STAGE0_BEGIN: u8 = 0x30;
/// Upload one 128-byte Rev 3 application page.
pub const CMD_STAGE0_PAGE: u8 = 0x31;
/// Verify CRC-32 and CRC-16 and arm Rev 3 page serving.
pub const CMD_STAGE0_ARM: u8 = 0x32;
/// Query Rev 3 staging and recovery progress.
pub const CMD_STAGE0_STATUS: u8 = 0x33;
/// Queue the Rev 3 app command that enters Stage 0 recovery.
pub const CMD_STAGE0_ENTER_OTA: u8 = 0x34;
/// Reset Rev 3 staging state.
pub const CMD_STAGE0_RESET: u8 = 0x35;

/// Maximum raw TX chunk queued in a single `CMD_SEND_RAW` call.
pub const MAX_TX_CHUNK: usize = 160;
/// Maximum raw RX bytes buffered for `CMD_DRAIN_RX`.
pub const RX_RING_CAP: usize = 192;
/// Maximum length of a captured short VESC frame (`0x02 <len> <payload> <crc16> 0x03`).
pub const MAX_CAPTURED_FRAME: usize = 64;
/// Maximum reply size returned by any command handler.
pub const MAX_REPLY_LEN: usize = 2 + RX_RING_CAP;

const ACK_LEN: usize = 2;
const STATUS_HEADER_LEN: usize = 15;
const STAGE0_STATUS_LEN: usize = 12;

const _: () = assert!(MAX_TX_CHUNK >= lcm_protocol::stage0::RESPONSE_LEN && MAX_TX_CHUNK <= 0xff);

wire_enum! {
    /// Status code describing `HW_UART_DEV` initialization.
    pub enum UartStatus {
        /// Worker has not attempted `Uart::take_over` yet.
        NotStarted = 0,
        /// `HW_UART_DEV` is open at 115200 8N1 full-duplex.
        Ready = 1,
        /// Firmware did not expose the UART capability.
        Unavailable = 2,
        /// Another SDK owner already holds the UART.
        Busy = 3,
        /// Firmware rejected `uart_start`.
        Rejected = 4,
    }
}

impl UartStatus {
    pub(crate) const fn from_error(err: UartError) -> Self {
        match err {
            UartError::Unavailable => Self::Unavailable,
            UartError::Busy => Self::Busy,
            _ => Self::Rejected,
        }
    }

    /// Return the wire status code byte for `CMD_STATUS`.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.id()
    }
}

wire_enum! {
    /// State of the buffered local UART OTA sender.
    pub enum OtaState {
        /// No OTA image loaded.
        Idle = 0,
        /// Receiving 128-byte slot pages over BLE.
        Loading = 1,
        /// Verified application buffered; waiting for `lcm-bootloader` `REQUEST` polls.
        Armed = 2,
        /// Actively serving pages to `lcm-bootloader` over UART.
        Sending = 3,
        /// Received valid `CONFIRM` from `lcm-bootloader` for the expected version.
        Done = 4,
        /// The transfer failed.
        Error = 5,
    }
}

impl OtaState {
    /// Return the wire state byte for `CMD_STAGE0_STATUS`.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.id()
    }

    /// Return `true` when the bridge is actively waiting for or serving loader requests.
    #[must_use]
    pub const fn is_active(self) -> bool {
        match self {
            Self::Armed | Self::Sending => true,
            Self::Idle | Self::Loading | Self::Done | Self::Error => false,
        }
    }
}

/// Wire reply code returned by `CMD_STAGE0_PAGE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage0PageStatus {
    /// Page accepted into the Stage 0 image buffer; echoes the page index (`0..108`).
    Accepted(lcm_protocol::stage0::Stage0PageIndex),
    /// Payload length did not equal `PAGE_SIZE`.
    InvalidLength,
    /// Bridge was not in `Loading` state or page index was out of range.
    Rejected,
}

impl Stage0PageStatus {
    pub(crate) const fn as_u8(self) -> u8 {
        match self {
            Self::Accepted(page) => page.as_u8(),
            Self::InvalidLength => 0xfe,
            Self::Rejected => 0xff,
        }
    }
}

/// Decoded Stage 0 Rev 3 command (`0x30..=0x35`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage0Command<'a> {
    Begin,
    Page {
        page: Option<lcm_protocol::stage0::Stage0PageIndex>,
        data: Option<&'a [u8; lcm_protocol::PAGE_SIZE]>,
    },
    Arm {
        crc32: u32,
        crc16: u16,
    },
    Status,
    EnterOta,
    Reset,
}

/// Decoded `COMM_CUSTOM_APP_DATA` bridge command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command<'a> {
    Status,
    SendRaw(&'a [u8]),
    DrainRx,
    Reset,
    Stage0(Stage0Command<'a>),
}

impl<'a> Command<'a> {
    pub(crate) fn parse(packet: &'a [u8]) -> Option<Self> {
        let mut reader = LeReader::new(packet);
        match reader.read_u8().ok()? {
            CMD_STATUS => reader.is_empty().then_some(Self::Status),
            CMD_SEND_RAW => Some(Self::SendRaw(reader.rest())),
            CMD_DRAIN_RX => reader.is_empty().then_some(Self::DrainRx),
            CMD_RESET => reader.is_empty().then_some(Self::Reset),
            CMD_STAGE0_BEGIN => reader
                .is_empty()
                .then_some(Self::Stage0(Stage0Command::Begin)),
            CMD_STAGE0_PAGE => {
                let page = reader
                    .read_u8()
                    .ok()
                    .and_then(lcm_protocol::stage0::Stage0PageIndex::try_new);
                let data = <&[u8; lcm_protocol::PAGE_SIZE]>::try_from(reader.rest()).ok();
                Some(Self::Stage0(Stage0Command::Page { page, data }))
            }
            CMD_STAGE0_ARM => {
                let crc32 = reader.read_u32().ok()?;
                let crc16 = u16::from_be_bytes(reader.read_array::<2>().ok()?);
                reader
                    .is_empty()
                    .then_some(Self::Stage0(Stage0Command::Arm { crc32, crc16 }))
            }
            CMD_STAGE0_STATUS => reader
                .is_empty()
                .then_some(Self::Stage0(Stage0Command::Status)),
            CMD_STAGE0_ENTER_OTA => reader
                .is_empty()
                .then_some(Self::Stage0(Stage0Command::EnterOta)),
            CMD_STAGE0_RESET => reader
                .is_empty()
                .then_some(Self::Stage0(Stage0Command::Reset)),
            _ => None,
        }
    }
}

fn encode_ack(dst: &mut [u8; ACK_LEN], cmd: u8, status: u8) -> usize {
    *dst = [cmd, status];
    ACK_LEN
}

fn encode_status(reply: &mut [u8], status: &StatusSnapshot<'_>) -> Option<usize> {
    let frame_len = u8::try_from(status.last_frame.len()).ok()?;
    let total_len = STATUS_HEADER_LEN.checked_add(status.last_frame.len())?;
    if reply.len() < total_len {
        return None;
    }
    let mut writer = LeWriter::new(reply);
    writer.write_u8(CMD_STATUS).ok()?;
    writer.write_u8(status.uart_status.id()).ok()?;
    writer.write_u32(status.rx_bytes).ok()?;
    writer.write_u32(status.tx_bytes).ok()?;
    writer.write_u32(status.rx_frames).ok()?;
    writer.write_u8(frame_len).ok()?;
    writer.write_bytes(status.last_frame).ok()?;
    Some(writer.written())
}

fn encode_stage0_status(reply: &mut [u8], status: Stage0Snapshot) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<STAGE0_STATUS_LEN>()?;
    let mut writer = LeWriter::new(dst);
    writer.write_u8(CMD_STAGE0_STATUS).ok()?;
    writer.write_u8(status.state.id()).ok()?;
    writer.write_u8(status.pages_sent).ok()?;
    writer.write_u8(status.req_page).ok()?;
    writer.write_u32(status.req_version).ok()?;
    writer.write_u32(status.confirm_version).ok()?;
    Some(writer.written())
}

/// Handle one BLE `COMM_CUSTOM_APP_DATA` command against [`BridgeState`].
pub fn handle_command(state: &mut BridgeState, packet: &[u8], reply: &mut [u8]) -> Option<usize> {
    let command = Command::parse(packet)?;
    match command {
        Command::Status => {
            let status = state.status_snapshot();
            encode_status(reply, &status)
        }
        Command::SendRaw(payload) => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            let status_byte = state.queue_tx(payload).unwrap_or(0xff);
            Some(encode_ack(ack, CMD_SEND_RAW, status_byte))
        }
        Command::DrainRx => {
            let (hdr, body) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            let count = state.drain_rx(body);
            let count_u8 = u8::try_from(count).ok()?;
            *hdr = [CMD_DRAIN_RX, count_u8];
            Some(ACK_LEN.wrapping_add(count))
        }
        Command::Reset => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            state.reset_stats();
            Some(encode_ack(ack, CMD_RESET, 0))
        }
        Command::Stage0(command) => handle_stage0_command(state, command, reply),
    }
}

fn handle_stage0_command(
    state: &mut BridgeState,
    command: Stage0Command<'_>,
    reply: &mut [u8],
) -> Option<usize> {
    match command {
        Stage0Command::Begin => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            if state.stage0_snapshot().state.is_active() {
                return Some(encode_ack(ack, CMD_STAGE0_BEGIN, 1));
            }
            state.stage0_begin();
            Some(encode_ack(ack, CMD_STAGE0_BEGIN, 0))
        }
        Stage0Command::Page { page, data } => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            let status = match (page, data) {
                (_, None) => Stage0PageStatus::InvalidLength,
                (None, Some(_)) => Stage0PageStatus::Rejected,
                (Some(page), Some(bytes)) => state.stage0_write_page(page, bytes),
            };
            Some(encode_ack(ack, CMD_STAGE0_PAGE, status.as_u8()))
        }
        Stage0Command::Arm { crc32, crc16 } => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            let status = match state.stage0_arm(crc32, crc16) {
                Ok(()) => 0,
                Err(crate::staging::ArmError::NotLoading) => 1,
                Err(crate::staging::ArmError::IncompletePages) => 2,
                Err(crate::staging::ArmError::CrcMismatch) => 3,
                Err(crate::staging::ArmError::InvalidImage) => 4,
            };
            Some(encode_ack(ack, CMD_STAGE0_ARM, status))
        }
        Stage0Command::Status => encode_stage0_status(reply, state.stage0_snapshot()),
        Stage0Command::EnterOta => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            let queued = state.queue_stage0_enter_ota();
            Some(encode_ack(ack, CMD_STAGE0_ENTER_OTA, u8::from(!queued)))
        }
        Stage0Command::Reset => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            state.stage0_reset();
            Some(encode_ack(ack, CMD_STAGE0_RESET, 0))
        }
    }
}

#[cfg(test)]
mod tests;
