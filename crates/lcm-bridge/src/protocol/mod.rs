//! Wire protocol types, BLE command parser, reply encoder, and UART recovery codec.

use lcm_protocol::settings::SettingsAction;
use vesc_protocol::{LeReader, LeWriter, wire_enum};
use vescpkg_rs::UartError;

use crate::state::{
    BridgeState, HelloSnapshot, SettingsPollSnapshot, StatusSnapshot, UpdateSnapshot,
};

/// Command ID: read bridge status and the latest valid VESC frame seen from the LCM.
pub const CMD_STATUS: u8 = 0x01;
/// Command ID: compact startup/liveness status, embedded firmware version, and
/// optional auto-queued fresh settings read (`[0x02]` or `[0x02, 0x01]`).
pub const CMD_HELLO: u8 = 0x02;
/// Maximum age in milliseconds for a captured frame to count as live on initial connect.
pub const LIVE_FRAME_MAX_AGE_MS: u16 = 1_500;
/// Begin loading a Rev 3 single-slot image.
pub const CMD_UPDATE_BEGIN: u8 = 0x30;
/// Upload one 128-byte Rev 3 application page.
pub const CMD_UPDATE_PAGE: u8 = 0x31;
/// Verify CRC-16 and arm Rev 3 page serving.
pub const CMD_UPDATE_ARM: u8 = 0x32;
/// Query Rev 3 staging and recovery progress.
pub const CMD_UPDATE_STATUS: u8 = 0x33;
/// Queue the Rev 3 app command that enters bootloader recovery.
pub const CMD_UPDATE_ENTER_OTA: u8 = 0x34;
/// Reset Rev 3 staging state.
pub const CMD_UPDATE_RESET: u8 = 0x35;
/// Query (`[0x36]`) or arm (`[0x36, 0x01]`) the compile-time bundled `.lcm` image.
pub const CMD_UPDATE_EMBEDDED: u8 = 0x36;
/// Queue a remote settings read from the LCM app (`[0x40]`).
pub const CMD_SETTINGS_GET: u8 = 0x40;
/// Queue a remote settings write to the LCM app (`[0x41, op, value]`).
pub const CMD_SETTINGS_SET: u8 = 0x41;
/// Poll remote settings request state and last verified snapshot (`[0x42]`).
pub const CMD_SETTINGS_POLL: u8 = 0x42;
/// Cancel any in-flight remote settings request (`[0x43]`).
pub const CMD_SETTINGS_CANCEL: u8 = 0x43;

/// Maximum UART TX frame built by the worker (Rev 3 page response).
pub const MAX_TX_CHUNK: usize = lcm_protocol::update::RESPONSE_LEN;
/// Maximum length of a captured short VESC frame (`0x02 <len> <payload> <crc16> 0x03`).
pub const MAX_CAPTURED_FRAME: usize = 64;
/// Maximum reply size returned by any command handler (`CMD_STATUS` + captured frame).
pub const MAX_REPLY_LEN: usize = STATUS_HEADER_LEN + MAX_CAPTURED_FRAME;

const ACK_LEN: usize = 2;
const HELLO_LEN: usize = 18;
const HELLO_ACTION_AUTO_SETTINGS: u8 = 0x01;
const SETTINGS_ACK_LEN: usize = 3;
const SETTINGS_POLL_LEN: usize = 14;
const STATUS_HEADER_LEN: usize = 15;
const UPDATE_STATUS_LEN: usize = 12;
const EMBEDDED_INFO_LEN: usize = 6;
const EMBEDDED_ACTION_ARM: u8 = 0x01;

const SETTINGS_ACK_QUEUED: u8 = 0;
const SETTINGS_ACK_BUSY_OTA: u8 = 1;
const SETTINGS_ACK_BUSY_REQUEST: u8 = 2;
const SETTINGS_ACK_UART_UNAVAILABLE: u8 = 3;
const SETTINGS_ACK_NOT_READ: u8 = 4;
const SETTINGS_ACK_INVALID_VALUE: u8 = 5;
const SETTINGS_ACK_NOT_REQUESTED: u8 = 0xff;

const _: () = assert!(MAX_TX_CHUNK >= lcm_protocol::update::RESPONSE_LEN && MAX_TX_CHUNK <= 0xff);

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
    /// Classification of the most recently captured short VESC frame for `CMD_HELLO`.
    pub enum FrameKind {
        /// No valid app or loader frame recorded yet (or unrecognized frame).
        None = 0,
        /// Frame originated from the running LCM application.
        App = 1,
        /// Frame originated from the LCM bootloader/recovery loader.
        Loader = 2,
    }
}

impl FrameKind {
    /// Return `true` when the frame came from the running LCM app.
    #[must_use]
    pub const fn is_app(self) -> bool {
        match self {
            Self::App => true,
            Self::None | Self::Loader => false,
        }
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
    /// Return the wire state byte for `CMD_UPDATE_STATUS`.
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

/// Wire reply code returned by `CMD_UPDATE_PAGE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageStatus {
    /// Page accepted into the app image buffer; echoes the page index (`0..108`).
    Accepted(lcm_protocol::update::PageIndex),
    /// Payload length did not equal `PAGE_SIZE`.
    InvalidLength,
    /// Bridge was not in `Loading` state or page index was out of range.
    Rejected,
}

impl PageStatus {
    pub(crate) const fn as_u8(self) -> u8 {
        match self {
            Self::Accepted(page) => page.as_u8(),
            Self::InvalidLength => 0xfe,
            Self::Rejected => 0xff,
        }
    }
}

/// Decoded firmware update command (`0x30..=0x35`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateCommand<'a> {
    Begin,
    Page {
        page: Option<lcm_protocol::update::PageIndex>,
        data: Option<&'a [u8; lcm_protocol::PAGE_SIZE]>,
    },
    Arm {
        crc16: u16,
    },
    Status,
    EnterOta,
    Reset,
    EmbeddedInfo,
    ArmEmbedded,
}

/// Decoded remote settings BLE command (`0x40..=0x43`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsCommand {
    Get,
    Set { op: u8, value: u8 },
    Poll,
    Cancel,
}

/// Decoded `COMM_CUSTOM_APP_DATA` bridge command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command<'a> {
    Status,
    Hello { auto_read_settings: bool },
    Update(UpdateCommand<'a>),
    Settings(SettingsCommand),
}

impl<'a> Command<'a> {
    pub(crate) fn parse(packet: &'a [u8]) -> Option<Self> {
        let mut reader = LeReader::new(packet);
        match reader.read_u8().ok()? {
            CMD_STATUS => reader.is_empty().then_some(Self::Status),
            CMD_HELLO => {
                if reader.is_empty() {
                    Some(Self::Hello {
                        auto_read_settings: false,
                    })
                } else {
                    let action = reader.read_u8().ok()?;
                    (action == HELLO_ACTION_AUTO_SETTINGS && reader.is_empty()).then_some(
                        Self::Hello {
                            auto_read_settings: true,
                        },
                    )
                }
            }
            CMD_UPDATE_BEGIN => reader
                .is_empty()
                .then_some(Self::Update(UpdateCommand::Begin)),
            CMD_UPDATE_PAGE => {
                let page = reader
                    .read_u8()
                    .ok()
                    .and_then(lcm_protocol::update::PageIndex::try_new);
                let data = <&[u8; lcm_protocol::PAGE_SIZE]>::try_from(reader.rest()).ok();
                Some(Self::Update(UpdateCommand::Page { page, data }))
            }
            CMD_UPDATE_ARM => {
                let crc16 = u16::from_be_bytes(reader.read_array::<2>().ok()?);
                reader
                    .is_empty()
                    .then_some(Self::Update(UpdateCommand::Arm { crc16 }))
            }
            CMD_UPDATE_STATUS => reader
                .is_empty()
                .then_some(Self::Update(UpdateCommand::Status)),
            CMD_UPDATE_ENTER_OTA => reader
                .is_empty()
                .then_some(Self::Update(UpdateCommand::EnterOta)),
            CMD_UPDATE_RESET => reader
                .is_empty()
                .then_some(Self::Update(UpdateCommand::Reset)),
            CMD_UPDATE_EMBEDDED => {
                if reader.is_empty() {
                    Some(Self::Update(UpdateCommand::EmbeddedInfo))
                } else {
                    let action = reader.read_u8().ok()?;
                    (action == EMBEDDED_ACTION_ARM && reader.is_empty())
                        .then_some(Self::Update(UpdateCommand::ArmEmbedded))
                }
            }
            CMD_SETTINGS_GET => reader
                .is_empty()
                .then_some(Self::Settings(SettingsCommand::Get)),
            CMD_SETTINGS_SET => {
                let op = reader.read_u8().ok()?;
                let value = reader.read_u8().ok()?;
                reader
                    .is_empty()
                    .then_some(Self::Settings(SettingsCommand::Set { op, value }))
            }
            CMD_SETTINGS_POLL => reader
                .is_empty()
                .then_some(Self::Settings(SettingsCommand::Poll)),
            CMD_SETTINGS_CANCEL => reader
                .is_empty()
                .then_some(Self::Settings(SettingsCommand::Cancel)),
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

fn encode_update_status(reply: &mut [u8], status: UpdateSnapshot) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<UPDATE_STATUS_LEN>()?;
    let mut writer = LeWriter::new(dst);
    writer.write_u8(CMD_UPDATE_STATUS).ok()?;
    writer.write_u8(status.state.id()).ok()?;
    writer.write_u8(status.pages_sent).ok()?;
    writer.write_u8(status.req_page).ok()?;
    writer.write_u32(status.req_version).ok()?;
    writer.write_u32(status.confirm_version).ok()?;
    Some(writer.written())
}

fn encode_embedded_info(reply: &mut [u8], version: Option<u32>) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<EMBEDDED_INFO_LEN>()?;
    let mut writer = LeWriter::new(dst);
    writer.write_u8(CMD_UPDATE_EMBEDDED).ok()?;
    writer.write_u8(u8::from(version.is_some())).ok()?;
    writer.write_u32(version.unwrap_or(0)).ok()?;
    Some(writer.written())
}

fn encode_settings_ack(dst: &mut [u8; SETTINGS_ACK_LEN], cmd: u8, status: u8, seq: u8) -> usize {
    *dst = [cmd, status, seq];
    SETTINGS_ACK_LEN
}

fn encode_settings_poll(reply: &mut [u8], poll: SettingsPollSnapshot) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<SETTINGS_POLL_LEN>()?;
    let snap = poll.snapshot;
    let mut writer = LeWriter::new(dst);
    writer.write_u8(CMD_SETTINGS_POLL).ok()?;
    writer.write_u8(poll.phase.id()).ok()?;
    writer.write_u8(poll.seq).ok()?;
    writer.write_u8(poll.op).ok()?;
    writer.write_u8(u8::from(poll.has_snapshot)).ok()?;
    writer.write_u8(poll.status.id()).ok()?;
    writer.write_u8(snap.guard_flags).ok()?;
    writer.write_u8(snap.pref_flags).ok()?;
    writer.write_u8(snap.headlight_preset).ok()?;
    writer.write_u8(snap.headlight_brightness).ok()?;
    writer.write_u8(snap.idle_effect).ok()?;
    writer.write_u8(snap.ride_effect).ok()?;
    writer.write_u8(snap.duty_alert_pct).ok()?;
    writer.write_u8(snap.personal_color_hue).ok()?;
    Some(writer.written())
}

fn encode_hello(
    reply: &mut [u8],
    hello: HelloSnapshot,
    embedded_version: Option<u32>,
    settings_ack_status: u8,
    settings_seq: u8,
    settings_phase: u8,
) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<HELLO_LEN>()?;
    let mut writer = LeWriter::new(dst);
    writer.write_u8(CMD_HELLO).ok()?;
    writer.write_u8(hello.uart_status.id()).ok()?;
    writer.write_u32(hello.rx_frames).ok()?;
    writer.write_u16(hello.rx_age_ms).ok()?;
    writer.write_u8(hello.frame_kind.id()).ok()?;
    writer.write_u8(u8::from(embedded_version.is_some())).ok()?;
    writer.write_u32(embedded_version.unwrap_or(0)).ok()?;
    writer.write_u8(hello.ota_state.id()).ok()?;
    writer.write_u8(settings_ack_status).ok()?;
    writer.write_u8(settings_seq).ok()?;
    writer.write_u8(settings_phase).ok()?;
    Some(writer.written())
}

fn try_queue_settings_get(state: &mut BridgeState) -> (u8, u8) {
    if state.is_update_busy() {
        return (SETTINGS_ACK_BUSY_OTA, 0);
    }
    if state.is_settings_in_flight() {
        return (SETTINGS_ACK_BUSY_REQUEST, state.settings_snapshot().seq);
    }
    if state.uart_status() != UartStatus::Ready {
        return (SETTINGS_ACK_UART_UNAVAILABLE, 0);
    }
    (
        SETTINGS_ACK_QUEUED,
        state.queue_settings(SettingsAction::Get),
    )
}

/// Handle one BLE `COMM_CUSTOM_APP_DATA` command against [`BridgeState`].
pub fn handle_command(state: &mut BridgeState, packet: &[u8], reply: &mut [u8]) -> Option<usize> {
    let command = Command::parse(packet)?;
    match command {
        Command::Status => {
            let status = state.status_snapshot();
            encode_status(reply, &status)
        }
        Command::Hello { auto_read_settings } => {
            if reply.len() < HELLO_LEN {
                return None;
            }
            let (settings_ack, settings_seq) = if auto_read_settings && state.is_app_live() {
                try_queue_settings_get(state)
            } else {
                (SETTINGS_ACK_NOT_REQUESTED, state.settings_snapshot().seq)
            };
            let hello = state.hello_snapshot();
            let embedded_version = crate::embedded::EMBEDDED_APP.map(|app| app.version);
            let settings_phase = state.settings_snapshot().phase.id();
            encode_hello(
                reply,
                hello,
                embedded_version,
                settings_ack,
                settings_seq,
                settings_phase,
            )
        }
        Command::Update(command) => handle_update_command(state, command, reply),
        Command::Settings(command) => handle_settings_command(state, command, reply),
    }
}

fn handle_settings_command(
    state: &mut BridgeState,
    command: SettingsCommand,
    reply: &mut [u8],
) -> Option<usize> {
    match command {
        SettingsCommand::Get => {
            let (ack, _) = reply.split_first_chunk_mut::<SETTINGS_ACK_LEN>()?;
            let (status, seq) = try_queue_settings_get(state);
            Some(encode_settings_ack(ack, CMD_SETTINGS_GET, status, seq))
        }
        SettingsCommand::Set { op, value } => {
            let (ack, _) = reply.split_first_chunk_mut::<SETTINGS_ACK_LEN>()?;
            if state.is_update_busy() {
                return Some(encode_settings_ack(
                    ack,
                    CMD_SETTINGS_SET,
                    SETTINGS_ACK_BUSY_OTA,
                    0,
                ));
            }
            if state.is_settings_in_flight() {
                return Some(encode_settings_ack(
                    ack,
                    CMD_SETTINGS_SET,
                    SETTINGS_ACK_BUSY_REQUEST,
                    state.settings_snapshot().seq,
                ));
            }
            if state.uart_status() != UartStatus::Ready {
                return Some(encode_settings_ack(
                    ack,
                    CMD_SETTINGS_SET,
                    SETTINGS_ACK_UART_UNAVAILABLE,
                    0,
                ));
            }
            if !state.has_settings_snapshot() {
                return Some(encode_settings_ack(
                    ack,
                    CMD_SETTINGS_SET,
                    SETTINGS_ACK_NOT_READ,
                    0,
                ));
            }
            let Some(action) = SettingsAction::from_raw(op, value) else {
                return Some(encode_settings_ack(
                    ack,
                    CMD_SETTINGS_SET,
                    SETTINGS_ACK_INVALID_VALUE,
                    0,
                ));
            };
            if action == SettingsAction::Get {
                return Some(encode_settings_ack(
                    ack,
                    CMD_SETTINGS_SET,
                    SETTINGS_ACK_INVALID_VALUE,
                    0,
                ));
            }
            let seq = state.queue_settings(action);
            Some(encode_settings_ack(
                ack,
                CMD_SETTINGS_SET,
                SETTINGS_ACK_QUEUED,
                seq,
            ))
        }
        SettingsCommand::Poll => encode_settings_poll(reply, state.settings_snapshot()),
        SettingsCommand::Cancel => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            state.cancel_settings();
            Some(encode_ack(ack, CMD_SETTINGS_CANCEL, 0))
        }
    }
}

fn handle_update_command(
    state: &mut BridgeState,
    command: UpdateCommand<'_>,
    reply: &mut [u8],
) -> Option<usize> {
    match command {
        UpdateCommand::Begin => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            if state.update_snapshot().state.is_active() || state.is_settings_in_flight() {
                return Some(encode_ack(ack, CMD_UPDATE_BEGIN, 1));
            }
            state.update_begin();
            Some(encode_ack(ack, CMD_UPDATE_BEGIN, 0))
        }
        UpdateCommand::Page { page, data } => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            let status = match (page, data) {
                (_, None) => PageStatus::InvalidLength,
                (None, Some(_)) => PageStatus::Rejected,
                (Some(page), Some(bytes)) => state.update_write_page(page, bytes),
            };
            Some(encode_ack(ack, CMD_UPDATE_PAGE, status.as_u8()))
        }
        UpdateCommand::Arm { crc16 } => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            let status = match state.update_arm(crc16) {
                Ok(()) => 0,
                Err(crate::staging::ArmError::NotLoading) => 1,
                Err(crate::staging::ArmError::IncompletePages) => 2,
                Err(crate::staging::ArmError::CrcMismatch) => 3,
                Err(crate::staging::ArmError::InvalidImage) => 4,
            };
            Some(encode_ack(ack, CMD_UPDATE_ARM, status))
        }
        UpdateCommand::Status => encode_update_status(reply, state.update_snapshot()),
        UpdateCommand::EnterOta => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            if state.is_settings_in_flight() {
                return Some(encode_ack(ack, CMD_UPDATE_ENTER_OTA, 1));
            }
            let queued = state.queue_update_enter_ota();
            Some(encode_ack(ack, CMD_UPDATE_ENTER_OTA, u8::from(!queued)))
        }
        UpdateCommand::Reset => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            state.update_reset();
            Some(encode_ack(ack, CMD_UPDATE_RESET, 0))
        }
        UpdateCommand::EmbeddedInfo => {
            let version = crate::embedded::EMBEDDED_APP.map(|app| app.version);
            encode_embedded_info(reply, version)
        }
        UpdateCommand::ArmEmbedded => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            if state.update_snapshot().state.is_active() || state.is_settings_in_flight() {
                return Some(encode_ack(ack, CMD_UPDATE_EMBEDDED, 1));
            }
            let Some(app) = crate::embedded::EMBEDDED_APP else {
                return Some(encode_ack(ack, CMD_UPDATE_EMBEDDED, 2));
            };
            let status = match state.update_arm_fallback(app.bytes, app.crc16) {
                Ok(()) => 0,
                Err(_) => 3,
            };
            Some(encode_ack(ack, CMD_UPDATE_EMBEDDED, status))
        }
    }
}

#[cfg(test)]
mod tests;
