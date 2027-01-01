//! Wire protocol types, BLE command parser, reply encoder, and UART recovery codec.

mod ui;

pub use ui::UiCommand;
#[cfg(test)]
use ui::encode_snapshot as encode_ui_snapshot;

use lcm_protocol::settings::SettingsAction;
use vesc_protocol::{LeReader, wire_enum};
use vescpkg_rs::UartError;

use crate::state::{
    BridgeState, HelloSnapshot, SettingsPollSnapshot, StatusSnapshot, UpdateSnapshot,
};
#[cfg(test)]
use crate::state::{SessionToken, SettingsIntent, SettingsIntentKind, UiSnapshot};
pub use lcm_protocol::bridge::{
    CMD_HELLO, CMD_SETTINGS_CANCEL, CMD_SETTINGS_GET, CMD_SETTINGS_POLL, CMD_SETTINGS_SET,
    CMD_STATUS, CMD_UI_SESSION, CMD_UPDATE_ARM, CMD_UPDATE_BEGIN, CMD_UPDATE_EMBEDDED,
    CMD_UPDATE_ENTER_OTA, CMD_UPDATE_PAGE, CMD_UPDATE_RESET, CMD_UPDATE_STATUS,
    UPDATE_STATUS_REPLY_LEN,
};

/// Maximum age in milliseconds for a captured frame to count as live on initial connect.
pub const LIVE_FRAME_MAX_AGE_MS: u16 = 1_500;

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
const UPDATE_STATUS_LEN: usize = UPDATE_STATUS_REPLY_LEN;
const EMBEDDED_INFO_LEN: usize = 6;
const EMBEDDED_ACTION_ARM: u8 = 0x01;
const UI_PREFIX_LEN: usize = 5;
const UI_INTENT_ACK_LEN: usize = UI_PREFIX_LEN + 1;
const UI_POLL_REPLY_LEN: usize = 37;
const UI_OPEN: u8 = 0;
const UI_POLL: u8 = 1;
const UI_PAGE: u8 = 2;
const UI_INTENT: u8 = 3;
const UI_BEGIN_IMAGE: u8 = 0;
const UI_ARM_EMBEDDED: u8 = 1;
const UI_RETRY_RECOVERY: u8 = 2;
const UI_RESET_UPDATE: u8 = 3;
const UI_SETTINGS: u8 = 4;
const UI_CANCEL_SETTINGS: u8 = 5;
const UI_STATUS_OK: u8 = 0;
const UI_STATUS_STALE: u8 = 1;
const UI_STATUS_BUSY: u8 = 2;
const UI_STATUS_INVALID: u8 = 3;
const UI_STATUS_STATE: u8 = 4;
const UI_STATUS_DUPLICATE: u8 = 5;
const UI_STATUS_QUEUED: u8 = 6;
const UI_STATUS_IGNORED: u8 = 7;
pub const PRESENCE_ABSENT: u8 = 0;
pub const PRESENCE_PRESENT: u8 = 1;
pub const UPDATE_BEGIN_STARTED: u8 = 0;
pub const UPDATE_BEGIN_REJECTED: u8 = 1;
pub const UPDATE_ARM_STARTED: u8 = 0;
pub const UPDATE_ARM_ALREADY_ACTIVE: u8 = 1;

const _: () = assert!(MAX_TX_CHUNK >= lcm_protocol::update::RESPONSE_LEN && MAX_TX_CHUNK <= 0xff);

wire_enum! {
    pub(crate) enum SettingsAck {
        Queued = 0,
        BusyOta = 1,
        BusyRequest = 2,
        UartUnavailable = 3,
        NotRead = 4,
        InvalidValue = 5,
        NotRequested = 0xff,
    }
}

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
pub enum PageStatus {
    /// Page accepted into the app image buffer; echoes the page index (`0..112`).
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
pub enum UpdateCommand<'a> {
    Begin,
    Page(
        Result<
            (
                lcm_protocol::update::PageIndex,
                &'a [u8; lcm_protocol::PAGE_SIZE],
            ),
            PageStatus,
        >,
    ),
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
pub enum SettingsCommand {
    Get,
    Set { op: u8, value: u8 },
    Poll,
    Cancel,
}

/// Decoded `COMM_CUSTOM_APP_DATA` bridge command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command<'a> {
    Status,
    Hello { auto_read_settings: bool },
    Update(UpdateCommand<'a>),
    Settings(SettingsCommand),
    Ui(UiCommand<'a>),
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
                let data = <&[u8; lcm_protocol::PAGE_SIZE]>::try_from(reader.rest());
                let page = match (page, data) {
                    (_, Err(_)) => Err(PageStatus::InvalidLength),
                    (None, Ok(_)) => Err(PageStatus::Rejected),
                    (Some(page), Ok(bytes)) => Ok((page, bytes)),
                };
                Some(Self::Update(UpdateCommand::Page(page)))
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
            CMD_UI_SESSION => ui::parse_command(&mut reader).map(Self::Ui),
            _ => None,
        }
    }
}

fn encode_ack(dst: &mut [u8; ACK_LEN], cmd: u8, status: u8) -> usize {
    *dst = [cmd, status];
    ACK_LEN
}

fn encode_status(reply: &mut [u8], status: &StatusSnapshot<'_>) -> Option<usize> {
    let total_len = STATUS_HEADER_LEN + usize::from(status.last_frame_len);
    let (header, last_frame) = reply
        .get_mut(..total_len)?
        .split_first_chunk_mut::<STATUS_HEADER_LEN>()?;
    let rx_bytes = status.rx_bytes.to_le_bytes();
    let tx_bytes = status.tx_bytes.to_le_bytes();
    let rx_frames = status.rx_frames.to_le_bytes();
    *header = [
        CMD_STATUS,
        status.uart_status.id(),
        rx_bytes[0],
        rx_bytes[1],
        rx_bytes[2],
        rx_bytes[3],
        tx_bytes[0],
        tx_bytes[1],
        tx_bytes[2],
        tx_bytes[3],
        rx_frames[0],
        rx_frames[1],
        rx_frames[2],
        rx_frames[3],
        status.last_frame_len,
    ];
    for (dst, src) in last_frame.iter_mut().zip(status.last_frame) {
        *dst = *src;
    }
    Some(total_len)
}

fn encode_update_status(reply: &mut [u8], status: UpdateSnapshot) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<UPDATE_STATUS_LEN>()?;
    let req_version = status.req_version.to_le_bytes();
    let confirm_version = status.confirm_version.to_le_bytes();
    *dst = [
        CMD_UPDATE_STATUS,
        status.state.id(),
        status.pages_sent,
        status.req_page,
        req_version[0],
        req_version[1],
        req_version[2],
        req_version[3],
        confirm_version[0],
        confirm_version[1],
        confirm_version[2],
        confirm_version[3],
    ];
    Some(UPDATE_STATUS_LEN)
}

fn encode_embedded_info(reply: &mut [u8], version: Option<u32>) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<EMBEDDED_INFO_LEN>()?;
    let version_bytes = version.unwrap_or(0).to_le_bytes();
    *dst = [
        CMD_UPDATE_EMBEDDED,
        if version.is_some() {
            PRESENCE_PRESENT
        } else {
            PRESENCE_ABSENT
        },
        version_bytes[0],
        version_bytes[1],
        version_bytes[2],
        version_bytes[3],
    ];
    Some(EMBEDDED_INFO_LEN)
}

fn encode_settings_ack(dst: &mut [u8; SETTINGS_ACK_LEN], cmd: u8, status: u8, seq: u8) -> usize {
    *dst = [cmd, status, seq];
    SETTINGS_ACK_LEN
}

fn encode_settings_poll(reply: &mut [u8], poll: SettingsPollSnapshot<'_>) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<SETTINGS_POLL_LEN>()?;
    let snap = poll.snapshot;
    *dst = [
        CMD_SETTINGS_POLL,
        poll.phase.id(),
        poll.seq,
        poll.op,
        if poll.has_snapshot {
            PRESENCE_PRESENT
        } else {
            PRESENCE_ABSENT
        },
        poll.status.id(),
        snap.guard_flags(),
        snap.pref_flags(),
        snap.headlight_preset(),
        snap.headlight_brightness(),
        snap.idle_effect(),
        snap.ride_effect(),
        snap.duty_alert_pct(),
        snap.personal_color_hue(),
    ];
    Some(SETTINGS_POLL_LEN)
}

#[derive(Clone, Copy)]
struct HelloReply {
    hello: HelloSnapshot,
    embedded_version: Option<u32>,
    settings_ack_status: u8,
    settings_seq: u8,
    settings_phase: u8,
}

fn encode_hello_into(dst: &mut [u8; HELLO_LEN], reply: HelloReply) -> usize {
    let rx_frames = reply.hello.rx_frames.to_le_bytes();
    let rx_age_ms = reply.hello.rx_age_ms.to_le_bytes();
    let has_embedded = reply.embedded_version.is_some();
    let embedded_version = reply.embedded_version.unwrap_or(0).to_le_bytes();
    *dst = [
        CMD_HELLO,
        reply.hello.uart_status.id(),
        rx_frames[0],
        rx_frames[1],
        rx_frames[2],
        rx_frames[3],
        rx_age_ms[0],
        rx_age_ms[1],
        reply.hello.frame_kind.id(),
        if has_embedded {
            PRESENCE_PRESENT
        } else {
            PRESENCE_ABSENT
        },
        embedded_version[0],
        embedded_version[1],
        embedded_version[2],
        embedded_version[3],
        reply.hello.ota_state.id(),
        reply.settings_ack_status,
        reply.settings_seq,
        reply.settings_phase,
    ];
    HELLO_LEN
}

#[cfg(test)]
fn encode_hello(
    reply: &mut [u8],
    hello: HelloSnapshot,
    embedded_version: Option<u32>,
    settings_ack_status: u8,
    settings_seq: u8,
    settings_phase: u8,
) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<HELLO_LEN>()?;
    Some(encode_hello_into(
        dst,
        HelloReply {
            hello,
            embedded_version,
            settings_ack_status,
            settings_seq,
            settings_phase,
        },
    ))
}

fn settings_preflight(state: &BridgeState) -> Option<(SettingsAck, u8)> {
    if state.is_update_busy() {
        return Some((SettingsAck::BusyOta, 0));
    }
    if state.is_settings_in_flight() {
        return Some((SettingsAck::BusyRequest, state.settings_snapshot().seq));
    }
    if state.uart_status() != UartStatus::Ready {
        return Some((SettingsAck::UartUnavailable, 0));
    }
    None
}

fn try_queue_settings_get(state: &mut BridgeState) -> (SettingsAck, u8) {
    if let Some(err) = settings_preflight(state) {
        return err;
    }
    (
        SettingsAck::Queued,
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
            let (hello_reply, _) = reply.split_first_chunk_mut::<HELLO_LEN>()?;
            let (settings_ack, settings_seq) = if auto_read_settings && state.is_app_live() {
                try_queue_settings_get(state)
            } else {
                (SettingsAck::NotRequested, state.settings_snapshot().seq)
            };
            let hello = state.hello_snapshot();
            let embedded_version = crate::embedded::EMBEDDED_APP.map(|app| app.version.get());
            let settings_phase = state.settings_snapshot().phase.id();
            Some(encode_hello_into(
                hello_reply,
                HelloReply {
                    hello,
                    embedded_version,
                    settings_ack_status: settings_ack.id(),
                    settings_seq,
                    settings_phase,
                },
            ))
        }
        Command::Update(command) => handle_update_command(state, command, reply),
        Command::Settings(command) => handle_settings_command(state, command, reply),
        Command::Ui(command) => ui::handle_command(state, command, reply),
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
            Some(encode_settings_ack(ack, CMD_SETTINGS_GET, status.id(), seq))
        }
        SettingsCommand::Set { op, value } => {
            let (ack, _) = reply.split_first_chunk_mut::<SETTINGS_ACK_LEN>()?;
            let (status, seq) = if let Some(err) = settings_preflight(state) {
                err
            } else if !state.has_settings_snapshot() {
                (SettingsAck::NotRead, 0)
            } else if let Some(action) =
                SettingsAction::from_raw(op, value).filter(|&a| a != SettingsAction::Get)
            {
                (SettingsAck::Queued, state.queue_settings(action))
            } else {
                (SettingsAck::InvalidValue, 0)
            };
            Some(encode_settings_ack(ack, CMD_SETTINGS_SET, status.id(), seq))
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
            if state.is_ota_active() || state.is_settings_in_flight() {
                return Some(encode_ack(ack, CMD_UPDATE_BEGIN, UPDATE_BEGIN_REJECTED));
            }
            state.update_begin();
            Some(encode_ack(ack, CMD_UPDATE_BEGIN, UPDATE_BEGIN_STARTED))
        }
        UpdateCommand::Page(page) => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            let status = match page {
                Err(status) => status,
                Ok((page, bytes)) => state.update_write_page(page, bytes),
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
            let version = crate::embedded::EMBEDDED_APP.map(|app| app.version.get());
            encode_embedded_info(reply, version)
        }
        UpdateCommand::ArmEmbedded => {
            let (ack, _) = reply.split_first_chunk_mut::<ACK_LEN>()?;
            if state.is_ota_active() || state.is_settings_in_flight() {
                return Some(encode_ack(
                    ack,
                    CMD_UPDATE_EMBEDDED,
                    UPDATE_ARM_ALREADY_ACTIVE,
                ));
            }
            let Some(app) = crate::embedded::EMBEDDED_APP else {
                return Some(encode_ack(ack, CMD_UPDATE_EMBEDDED, 2));
            };
            let status = match state.update_arm_fallback(app.bytes, app.crc16) {
                Ok(()) => UPDATE_ARM_STARTED,
                Err(_) => 3,
            };
            Some(encode_ack(ack, CMD_UPDATE_EMBEDDED, status))
        }
    }
}

#[cfg(test)]
mod tests;
