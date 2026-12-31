//! Shared bridge state between the UART polling worker and BLE app-data handler.

mod settings_session;
#[cfg(test)]
mod tests;
mod update_session;

use core::num::NonZeroU8;

use lcm_protocol::settings::{self, SettingsAction};
use vesc_protocol::ShortFrameDecoder;

pub use self::settings_session::SettingsPollSnapshot;
use self::settings_session::SettingsSession;
use self::update_session::UpdateSession;
use crate::protocol::{
    FrameKind, LIVE_FRAME_MAX_AGE_MS, MAX_CAPTURED_FRAME, MAX_TX_CHUNK, OtaState, PageStatus,
    UartStatus,
};
use crate::staging::{ArmError, SessionGen};

/// Most recently captured valid short VESC frame seen on the LCM UART.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct CapturedFrame {
    bytes: [u8; MAX_CAPTURED_FRAME],
    len: u8,
}

impl CapturedFrame {
    #[cfg(test)]
    const fn new() -> Self {
        Self {
            bytes: [0; MAX_CAPTURED_FRAME],
            len: 0,
        }
    }

    fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible> {
        vescpkg_rs::init_in_place!(Self {
            bytes: vescpkg_rs::init_zeroed_bytes(),
            len: 0,
        })
    }

    fn record(&mut self, frame: &[u8]) -> bool {
        let (Some(dst), Ok(len_u8)) =
            (self.bytes.get_mut(..frame.len()), u8::try_from(frame.len()))
        else {
            return false;
        };
        dst.copy_from_slice(frame);
        self.len = len_u8;
        true
    }

    fn as_slice(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.len)).unwrap_or(&[])
    }
}

/// Compact TX action returned from a short worker state phase.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub enum TxAction {
    None,
    SendPage {
        generation: SessionGen,
        page: lcm_protocol::update::PageIndex,
    },
    Raw {
        len: NonZeroU8,
    },
    SettingsRequest {
        seq: u8,
        len: NonZeroU8,
    },
    ReplySelectiveValues,
    ReplyRefloatPoll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateSnapshot {
    pub(crate) state: OtaState,
    pub(crate) pages_sent: u8,
    pub(crate) req_page: u8,
    pub(crate) req_version: u32,
    pub(crate) confirm_version: u32,
}

/// Read-only snapshot of bridge status counters and latest captured frame for `CMD_STATUS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusSnapshot<'a> {
    pub(crate) uart_status: UartStatus,
    pub(crate) rx_bytes: u32,
    pub(crate) tx_bytes: u32,
    pub(crate) rx_frames: u32,
    pub(crate) last_frame: &'a [u8],
}

/// Compact read-only snapshot encoded into `CMD_HELLO`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelloSnapshot {
    pub(crate) uart_status: UartStatus,
    pub(crate) rx_frames: u32,
    pub(crate) rx_age_ms: u16,
    pub(crate) frame_kind: FrameKind,
    pub(crate) ota_state: OtaState,
}

/// Shared state between the UART polling worker and BLE `COMM_CUSTOM_APP_DATA`.
pub struct BridgeState {
    uart_status: UartStatus,
    rx_bytes: u32,
    tx_bytes: u32,
    rx_frames: u32,
    ms_since_frame_rx: u16,
    last_frame_kind: FrameKind,
    last_frame: CapturedFrame,
    parser: ShortFrameDecoder<MAX_CAPTURED_FRAME>,
    update: UpdateSession,
    settings: SettingsSession,
}

#[cfg(test)]
impl Default for BridgeState {
    fn default() -> Self {
        Self::new()
    }
}

impl BridgeState {
    /// Initialize [`BridgeState`] directly in loader-owned heap memory without
    /// staging the OTA buffers on the `LispBM` init thread stack.
    pub(crate) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            uart_status: UartStatus::NotStarted,
            rx_bytes: 0,
            tx_bytes: 0,
            rx_frames: 0,
            ms_since_frame_rx: u16::MAX,
            last_frame_kind: FrameKind::None,
            last_frame: CapturedFrame::init_in_place(),
            parser: ShortFrameDecoder::new(),
            update: UpdateSession::init_in_place(),
            settings: SettingsSession::init_in_place(),
        })
    }

    /// Create a fresh bridge state with empty buffers.
    #[cfg(test)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            uart_status: UartStatus::NotStarted,
            rx_bytes: 0,
            tx_bytes: 0,
            rx_frames: 0,
            ms_since_frame_rx: u16::MAX,
            last_frame_kind: FrameKind::None,
            last_frame: CapturedFrame::new(),
            parser: ShortFrameDecoder::new(),
            update: UpdateSession::new(),
            settings: SettingsSession::new(),
        }
    }

    fn push_rx_byte_deferred(&mut self, byte: u8, ota_reply: &mut [u8; MAX_TX_CHUNK]) -> TxAction {
        self.rx_bytes = self.rx_bytes.wrapping_add(1);
        let Ok(Some(frame)) = self.parser.push(byte) else {
            return TxAction::None;
        };
        self.rx_frames = self.rx_frames.wrapping_add(1);
        if !self.last_frame.record(frame) {
            self.last_frame_kind = FrameKind::None;
            self.ms_since_frame_rx = 0;
            return TxAction::None;
        }
        // Parse the recorded copy so `self.parser`'s mutable borrow ends before
        // accessing `self.update` and `self.settings` below.
        let Some(payload) = vesc_protocol::parse_short_frame(self.last_frame.as_slice()) else {
            self.last_frame_kind = FrameKind::None;
            self.ms_since_frame_rx = 0;
            return TxAction::None;
        };
        self.last_frame_kind = classify_frame_kind(payload);
        self.ms_since_frame_rx = 0;
        // The app drains RX before every request, then listens for just 30 ms.
        // Answer the next CRC-checked GET_VALUES or Refloat poll in this tick.
        if let Some(poll) = classify_app_poll(payload) {
            let enter = self.update.take_enter_ota_into(ota_reply);
            if let TxAction::Raw { .. } = enter {
                return enter;
            }
            if !self.is_update_busy() {
                if let Some((seq, len)) = self.settings.take_tx_into(ota_reply) {
                    return TxAction::SettingsRequest { seq, len };
                }
                self.settings.note_app_poll();
            }
            match poll {
                AppPoll::SelectiveValues
                    if payload == vesc_protocol::telemetry::VALUES_SETUP_LCM_REQUEST =>
                {
                    return TxAction::ReplySelectiveValues;
                }
                AppPoll::Refloat => return TxAction::ReplyRefloatPoll,
                AppPoll::LegacyValues | AppPoll::SelectiveValues => {}
            }
        }
        if let Some(response) = settings::decode_response_payload(payload) {
            let _ = self.settings.handle_response(response);
            return TxAction::ReplySelectiveValues;
        }
        if let Some(update_event) = lcm_protocol::update::decode_request_payload(payload) {
            return self
                .update
                .handle_rx_event(update_event, payload, ota_reply);
        }
        TxAction::None
    }

    /// Record one received byte from the LCM UART. Returns an immediate OTA
    /// `MAX_TX_CHUNK` frame if an armed/sending transfer matched a loader `REQUEST`.
    #[cfg(test)]
    pub fn push_rx_byte(&mut self, byte: u8, ota_reply: &mut [u8; MAX_TX_CHUNK]) -> bool {
        match self.push_rx_byte_deferred(byte, ota_reply) {
            TxAction::SendPage { generation, page } => {
                self.record_update_sent(generation, page, lcm_protocol::update::RESPONSE_LEN);
                true
            }
            TxAction::None
            | TxAction::Raw { .. }
            | TxAction::SettingsRequest { .. }
            | TxAction::ReplySelectiveValues
            | TxAction::ReplyRefloatPoll => false,
        }
    }

    /// Advance through `chunk[*offset..]` until a recovery response is prepared
    /// in `tx_buf` or all bytes have been consumed.
    pub(crate) fn process_rx_until_action(
        &mut self,
        chunk: &[u8],
        offset: &mut usize,
        tx_buf: &mut [u8; MAX_TX_CHUNK],
    ) -> TxAction {
        let Some(remaining) = chunk.get(*offset..) else {
            return TxAction::None;
        };
        for &byte in remaining {
            *offset = offset.saturating_add(1);
            let action = self.push_rx_byte_deferred(byte, tx_buf);
            match action {
                TxAction::None => {}
                TxAction::SendPage { .. }
                | TxAction::Raw { .. }
                | TxAction::SettingsRequest { .. }
                | TxAction::ReplySelectiveValues
                | TxAction::ReplyRefloatPoll => return action,
            }
        }
        TxAction::None
    }

    pub(crate) fn set_uart_status(&mut self, status: UartStatus) {
        self.uart_status = status;
    }

    pub(crate) fn record_tx_bytes(&mut self, written: usize) {
        if let Ok(written_u32) = u32::try_from(written) {
            self.tx_bytes = self.tx_bytes.wrapping_add(written_u32);
        }
    }

    pub(crate) fn record_update_sent(
        &mut self,
        generation: SessionGen,
        page: lcm_protocol::update::PageIndex,
        written: usize,
    ) {
        self.record_tx_bytes(written);
        self.update.record_sent(generation, page, written);
    }

    pub(crate) fn queue_update_enter_ota(&mut self) -> bool {
        self.update.queue_enter_ota()
    }

    pub(crate) fn update_begin(&mut self) {
        self.update.begin();
    }

    pub(crate) fn update_write_page(
        &mut self,
        page: lcm_protocol::update::PageIndex,
        bytes: &[u8; lcm_protocol::PAGE_SIZE],
    ) -> PageStatus {
        self.update.write_page(page, bytes)
    }

    pub(crate) fn update_arm(&mut self, crc16: u16) -> Result<(), ArmError> {
        self.update.arm(crc16)
    }

    pub(crate) fn update_arm_fallback(
        &mut self,
        image: &'static [u8; lcm_protocol::update::APP_SLOT_SIZE],
        crc16: u16,
    ) -> Result<(), ArmError> {
        self.update.arm_fallback(image, crc16)
    }

    pub(crate) fn update_reset(&mut self) {
        self.update.reset();
    }

    pub(crate) const fn update_snapshot(&self) -> UpdateSnapshot {
        self.update.snapshot()
    }

    pub(crate) const fn is_ota_active(&self) -> bool {
        self.update.is_armed()
    }

    pub(crate) const fn is_update_busy(&self) -> bool {
        match self.update.snapshot().state {
            OtaState::Loading | OtaState::Armed | OtaState::Sending => true,
            OtaState::Idle | OtaState::Done | OtaState::Error => false,
        }
    }

    pub(crate) const fn is_settings_in_flight(&self) -> bool {
        self.settings.is_in_flight()
    }

    pub(crate) const fn has_settings_snapshot(&self) -> bool {
        self.settings.has_snapshot()
    }

    pub(crate) fn queue_settings(&mut self, action: SettingsAction) -> u8 {
        self.settings.queue(action)
    }

    pub(crate) fn cancel_settings(&mut self) {
        self.settings.cancel();
    }

    pub(crate) fn record_settings_sent(&mut self, seq: u8, written: usize) {
        self.record_tx_bytes(written);
        self.settings.record_tx_sent(seq, written);
    }

    pub(crate) fn tick_settings(&mut self) {
        self.settings.tick();
    }

    pub(crate) fn advance_rx_age_ms(&mut self, elapsed_ms: u16) {
        self.ms_since_frame_rx = self.ms_since_frame_rx.saturating_add(elapsed_ms);
    }

    pub(crate) const fn is_app_live(&self) -> bool {
        self.rx_frames > 0
            && self.last_frame_kind.is_app()
            && self.ms_since_frame_rx < LIVE_FRAME_MAX_AGE_MS
    }

    pub(crate) const fn settings_snapshot(&self) -> SettingsPollSnapshot {
        self.settings.poll_snapshot()
    }

    pub(crate) const fn uart_status(&self) -> UartStatus {
        self.uart_status
    }

    pub(crate) fn status_snapshot(&self) -> StatusSnapshot<'_> {
        StatusSnapshot {
            uart_status: self.uart_status,
            rx_bytes: self.rx_bytes,
            tx_bytes: self.tx_bytes,
            rx_frames: self.rx_frames,
            last_frame: self.last_frame.as_slice(),
        }
    }

    pub(crate) const fn hello_snapshot(&self) -> HelloSnapshot {
        HelloSnapshot {
            uart_status: self.uart_status,
            rx_frames: self.rx_frames,
            rx_age_ms: self.ms_since_frame_rx,
            frame_kind: self.last_frame_kind,
            ota_state: self.update.snapshot().state,
        }
    }
}

fn classify_frame_kind(payload: &[u8]) -> FrameKind {
    if lcm_protocol::update::decode_request_payload(payload).is_some() {
        return FrameKind::Loader;
    }
    if classify_app_poll(payload).is_some()
        || settings::decode_response_payload(payload).is_some()
        || (payload.len() == 3 && payload.first() == Some(&65))
    {
        return FrameKind::App;
    }
    FrameKind::None
}

enum AppPoll {
    LegacyValues,
    SelectiveValues,
    Refloat,
}

fn classify_app_poll(payload: &[u8]) -> Option<AppPoll> {
    if refloat_protocol::decode_vesc_payload_header(payload, refloat_protocol::Command::LcmPoll)
        .is_ok()
    {
        return Some(AppPoll::Refloat);
    }
    match payload {
        [vesc_protocol::comm::COMM_GET_VALUES] => Some(AppPoll::LegacyValues),
        [
            vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE,
            _,
            _,
            _,
            _,
        ] => Some(AppPoll::SelectiveValues),
        _ => None,
    }
}
