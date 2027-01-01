//! Shared bridge state between the UART polling worker and BLE app-data handler.

mod settings_session;
#[cfg(test)]
mod tests;
mod update_session;

pub use crate::ui_session::{
    OpenResult, PageDecision, SessionError, SessionToken, SettingsIntent, SettingsIntentKind,
    SettingsRequest, UiSession, UiUpdatePhase,
};
use lcm_protocol::settings::{self, SettingsAction};
use lcm_protocol::update::Message as UpdateMessage;

pub use self::settings_session::SettingsPhase;
pub use self::settings_session::SettingsPollSnapshot;
use self::settings_session::SettingsSession;
use self::update_session::UpdateSession;
use crate::protocol::{
    FrameKind, LIVE_FRAME_MAX_AGE_MS, MAX_CAPTURED_FRAME, MAX_TX_CHUNK, OtaState, PageStatus,
    UartStatus,
};
use crate::staging::{ArmError, SessionGen};

/// One buffer holds the last verified frame for status while the other receives.
struct CapturedFrame {
    buffers: [[u8; MAX_CAPTURED_FRAME]; 2],
    used: usize,
    receiving: bool,
    last_len: u8,
}

impl CapturedFrame {
    fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible> {
        vescpkg_rs::init_in_place!(Self {
            buffers: vescpkg_rs::pin_init::zeroed(),
            used: 0,
            receiving: false,
            last_len: 0,
        })
    }

    #[cfg(test)]
    const fn new() -> Self {
        Self {
            buffers: [[0; MAX_CAPTURED_FRAME]; 2],
            used: 0,
            receiving: false,
            last_len: 0,
        }
    }

    fn push(&mut self, byte: u8) -> Option<&[u8]> {
        let buf = self.buffers.get_mut(usize::from(self.receiving))?;
        // The SDK resets progress on completion and resynchronizes on a lost delimiter.
        let len = vesc_protocol::push_short_frame_byte(buf, &mut self.used, byte, true).ok()??;
        self.last_len = u8::try_from(len).ok()?;
        self.receiving = !self.receiving;
        // CRC and delimiters were checked above. Return only the payload.
        let [_, _, payload @ .., _, _, _] = buf.get(..len)? else {
            return None;
        };
        Some(payload)
    }

    fn as_slice(&self) -> &[u8] {
        self.buffers
            .get(usize::from(!self.receiving))
            .and_then(|bytes| bytes.get(..usize::from(self.last_len)))
            .unwrap_or(&[])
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
    EnterOta,
    SettingsRequest {
        seq: u8,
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

impl UpdateSnapshot {
    fn for_ui_session(mut self, phase: UiUpdatePhase) -> Self {
        if phase == UiUpdatePhase::Idle && matches!(self.state, OtaState::Done | OtaState::Error) {
            self.state = OtaState::Idle;
            self.pages_sent = 0;
        }
        self
    }
}

/// Compact state returned to the current QML UI session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiSnapshot<'a> {
    pub(crate) update_phase: UiUpdatePhase,
    pub(crate) update: UpdateSnapshot,
    pub(crate) target_version: u32,
    pub(crate) upload_page: u8,
    pub(crate) flags: UiSnapshotFlags,
    pub(crate) settings_current: Option<SettingsIntent>,
    pub(crate) settings: SettingsPollSnapshot<'a>,
    pub(crate) uart_status: UartStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiSnapshotFlags(u8);

impl UiSnapshotFlags {
    const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    #[cfg(test)]
    pub(crate) const fn from_bits_for_test(bits: u8) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u8 {
        self.0
    }
}

/// Read-only snapshot of bridge status counters and latest captured frame for `CMD_STATUS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusSnapshot<'a> {
    pub(crate) uart_status: UartStatus,
    pub(crate) rx_bytes: u32,
    pub(crate) tx_bytes: u32,
    pub(crate) rx_frames: u32,
    pub(crate) last_frame: &'a [u8],
    pub(crate) last_frame_len: u8,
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
    capture: CapturedFrame,
    update: UpdateSession,
    settings: SettingsSession,
    ui: UiSession,
}

const _: () = assert!(core::mem::size_of::<BridgeState>() <= 20_480);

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
            capture: CapturedFrame::init_in_place(),
            update: UpdateSession::init_in_place(),
            settings: SettingsSession::init_in_place(),
            ui: UiSession::new(),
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
            capture: CapturedFrame::new(),
            update: UpdateSession::new(),
            settings: SettingsSession::new(),
            ui: UiSession::new(),
        }
    }

    fn push_rx_byte_deferred(&mut self, byte: u8, ota_reply: &mut [u8; MAX_TX_CHUNK]) -> TxAction {
        self.rx_bytes = self.rx_bytes.wrapping_add(1);
        let Some(payload) = self.capture.push(byte) else {
            return TxAction::None;
        };
        self.rx_frames = self.rx_frames.wrapping_add(1);
        self.ms_since_frame_rx = 0;
        let decoded = classify_payload(payload);
        self.last_frame_kind = decoded.frame_kind();
        match decoded {
            DecodedPayload::AppPoll(poll) => {
                if self.update.take_enter_ota() {
                    return TxAction::EnterOta;
                }
                if !self.is_update_busy() {
                    if let Some(seq) = self.settings.take_tx_into(ota_reply) {
                        return TxAction::SettingsRequest { seq };
                    }
                    self.settings.note_app_poll();
                }
                match poll {
                    AppPoll::SelectiveValues => TxAction::ReplySelectiveValues,
                    AppPoll::Refloat => TxAction::ReplyRefloatPoll,
                    AppPoll::Other => TxAction::None,
                }
            }
            DecodedPayload::SettingsResponse(response) => {
                let _ = self.settings.handle_response(response);
                TxAction::ReplySelectiveValues
            }
            DecodedPayload::Update(event) => {
                let was_sending = self.update.state() == OtaState::Sending;
                let action = self.update.handle_rx_event(event, ota_reply);
                if !was_sending && self.update.state() == OtaState::Sending {
                    self.settings.invalidate_cache();
                    self.ui.invalidate_settings();
                } else if !self.settings.is_in_flight() {
                    // The loader is running, so the app must be read again.
                    self.ui.invalidate_settings();
                }
                action
            }
            DecodedPayload::ImuPoll | DecodedPayload::Other => TxAction::None,
        }
    }

    /// Record one received byte from the LCM UART. Returns an immediate OTA
    /// `MAX_TX_CHUNK` frame if an armed/sending transfer matched a loader `REQUEST`.
    #[cfg(test)]
    pub fn push_rx_byte(&mut self, byte: u8, ota_reply: &mut [u8; MAX_TX_CHUNK]) -> bool {
        match self.push_rx_byte_deferred(byte, ota_reply) {
            TxAction::SendPage { generation, page } => {
                self.record_update_sent(
                    generation,
                    page,
                    u16::try_from(lcm_protocol::update::RESPONSE_LEN).unwrap_or_default(),
                );
                true
            }
            TxAction::None
            | TxAction::EnterOta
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
                | TxAction::EnterOta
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

    pub(crate) fn record_tx_bytes(&mut self, written: u16) {
        self.tx_bytes = self.tx_bytes.wrapping_add(u32::from(written));
    }

    pub(crate) fn record_update_sent(
        &mut self,
        generation: SessionGen,
        page: lcm_protocol::update::PageIndex,
        written: u16,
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
        match self.update.state() {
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

    pub(crate) fn ui_open(&mut self) -> OpenResult {
        let result = self
            .ui
            .open(self.update.state(), self.settings.is_in_flight());
        if result.effects.cancel_settings {
            self.settings.cancel();
        }
        if result.effects.reset_update {
            self.update.reset();
        }
        result
    }

    pub(crate) fn ui_snapshot(&mut self, token: SessionToken) -> Option<UiSnapshot<'_>> {
        if !self.ui.touch(token) {
            return None;
        }
        Some(UiSnapshot {
            update_phase: self.ui.update_phase(),
            update: self
                .update_snapshot()
                .for_ui_session(self.ui.update_phase()),
            target_version: self.ui.target_version(),
            upload_page: self.ui.upload_page(),
            flags: UiSnapshotFlags::from_bits(
                u8::from(self.is_app_live())
                    | (u8::from(self.ui.watching_existing()) << 1)
                    | (u8::from(self.ui.settings_attempted()) << 2)
                    | (u8::from(self.ui.preview_unsupported()) << 3)
                    | (u8::from(self.ui.settings_loaded()) << 4)
                    // The upper three bits were reserved; legacy clients mask the lower five.
                    | (self.ui.update_error().id() << 5),
            ),
            settings_current: self.ui.settings_current(),
            settings: self.settings_snapshot(),
            uart_status: self.uart_status,
        })
    }

    pub(crate) fn ui_begin_image(
        &mut self,
        token: SessionToken,
        version: u32,
        crc16: u16,
    ) -> Result<(), SessionError> {
        let update_busy = self.is_update_busy();
        let settings_busy = self.is_settings_in_flight();
        self.ui
            .begin_image(token, version, crc16, update_busy, settings_busy)?;
        self.update.begin();
        Ok(())
    }

    pub(crate) fn ui_accept_page(
        &mut self,
        token: SessionToken,
        page: u8,
        bytes: &[u8; lcm_protocol::PAGE_SIZE],
    ) -> Result<PageDecision, SessionError> {
        let decision = self.ui.accept_page(token, page)?;
        if decision == PageDecision::Duplicate {
            self.update.touch_loading();
            return Ok(decision);
        }
        let page_index =
            lcm_protocol::update::PageIndex::try_new(page).ok_or(SessionError::PageOutOfRange)?;
        if self.update.write_page(page_index, bytes) != PageStatus::Accepted(page_index) {
            let _ = self.ui.fail_upload(token);
            self.update.reset();
            return Err(SessionError::NotUploading);
        }
        if let PageDecision::Complete { crc16 } = decision {
            let armed = self.update.arm(crc16).is_ok();
            self.ui.image_armed(token, armed)?;
            if !armed {
                self.update.reset();
                return Err(SessionError::InvalidImage);
            }
        }
        Ok(decision)
    }

    pub(crate) fn ui_arm_embedded(&mut self, token: SessionToken) -> Result<(), SessionError> {
        if self.is_update_busy() || self.is_settings_in_flight() {
            return Err(SessionError::Busy);
        }
        self.ui
            .touch(token)
            .then_some(())
            .ok_or(SessionError::StaleToken)?;
        let app = crate::embedded::EMBEDDED_APP.ok_or(SessionError::InvalidImage)?;
        self.ui
            .embedded_armed(token, app.version.get(), false, false)?;
        if self.update.arm_fallback(app.bytes, app.crc16).is_err() {
            let _ = self.ui.reset_update(token);
            self.update.reset();
            return Err(SessionError::InvalidImage);
        }
        Ok(())
    }

    pub(crate) fn ui_retry_recovery(&mut self, token: SessionToken) -> Result<(), SessionError> {
        self.ui.retry_recovery(token)
    }

    pub(crate) fn ui_reset_update(&mut self, token: SessionToken) -> Result<(), SessionError> {
        self.ui.reset_update(token)?;
        self.update.reset();
        Ok(())
    }

    pub(crate) fn ui_queue_settings(
        &mut self,
        token: SessionToken,
        intent: SettingsIntent,
    ) -> Result<SettingsRequest, SessionError> {
        if !self.ui.touch(token) {
            return Err(SessionError::StaleToken);
        }
        if self.is_update_busy() {
            return Err(SessionError::Busy);
        }
        if intent.kind != SettingsIntentKind::Read && !self.ui.settings_loaded() {
            return Err(SessionError::NotRead);
        }
        if settings_action(intent).is_none() {
            return Err(SessionError::InvalidIntent);
        }
        let bridge_busy = self.settings.is_in_flight();
        let request = self.ui.queue_settings(token, intent, bridge_busy)?;
        if let SettingsRequest::Start(intent) = request {
            let action = settings_action(intent).ok_or(SessionError::InvalidIntent)?;
            self.settings.queue(action);
        }
        Ok(request)
    }

    pub(crate) fn ui_cancel_settings(&mut self, token: SessionToken) -> Result<(), SessionError> {
        self.ui.cancel_settings(token)?;
        self.settings.cancel();
        Ok(())
    }

    pub(crate) fn record_settings_sent(&mut self, seq: u8, written: u16) {
        self.record_tx_bytes(written);
        self.settings.record_tx_sent(seq, written);
    }

    pub(crate) fn tick_settings(&mut self) {
        self.settings.tick();
    }

    pub(crate) fn tick_ui(&mut self, elapsed_ms: u16) {
        self.update.tick_loading(elapsed_ms);
        let update = self.update.snapshot();
        let effects = self.ui.advance(
            elapsed_ms,
            update.state,
            update.pages_sent,
            update.confirm_version,
        );
        if effects.cancel_settings {
            self.settings.cancel();
        }
        if effects.reset_update {
            self.update.reset();
        }
        if effects.enter_ota {
            let _ = self.update.queue_enter_ota();
        }

        if let Some(current) = self.ui.settings_current() {
            let phase = self.settings.poll_snapshot().phase;
            if matches!(
                phase,
                SettingsPhase::Done | SettingsPhase::Timeout | SettingsPhase::Unsupported
            ) {
                let settings = self.settings.poll_snapshot();
                if phase == SettingsPhase::Done && settings.has_snapshot {
                    self.ui.set_settings_loaded(true);
                } else if phase != SettingsPhase::Done || !settings.has_snapshot {
                    self.ui.set_settings_loaded(false);
                }
                let preview_unsupported = current.kind == SettingsIntentKind::Preview
                    || current.kind == SettingsIntentKind::ClearPreview;
                let preview_unsupported = preview_unsupported
                    && (phase == SettingsPhase::Unsupported
                        || settings.status == lcm_protocol::settings::SettingsStatus::InvalidValue);
                if let Some(next) = self.ui.settings_finished(preview_unsupported)
                    && let Some(action) = settings_action(next)
                {
                    self.settings.queue(action);
                }
            }
        }
    }

    pub(crate) fn advance_rx_age_ms(&mut self, elapsed_ms: u16) {
        self.ms_since_frame_rx = self.ms_since_frame_rx.saturating_add(elapsed_ms);
    }

    pub(crate) const fn is_app_live(&self) -> bool {
        self.rx_frames > 0
            && self.last_frame_kind.is_app()
            && self.ms_since_frame_rx < LIVE_FRAME_MAX_AGE_MS
    }

    pub(crate) const fn settings_snapshot(&self) -> SettingsPollSnapshot<'_> {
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
            last_frame: self.capture.as_slice(),
            last_frame_len: self.capture.last_len,
        }
    }

    pub(crate) const fn hello_snapshot(&self) -> HelloSnapshot {
        HelloSnapshot {
            uart_status: self.uart_status,
            rx_frames: self.rx_frames,
            rx_age_ms: self.ms_since_frame_rx,
            frame_kind: self.last_frame_kind,
            ota_state: self.update.state(),
        }
    }
}

fn settings_action(intent: SettingsIntent) -> Option<SettingsAction> {
    match intent.kind {
        SettingsIntentKind::Read => Some(SettingsAction::Get),
        SettingsIntentKind::Preview
        | SettingsIntentKind::ClearPreview
        | SettingsIntentKind::Commit => SettingsAction::from_raw(intent.op, intent.value)
            .filter(|action| *action != SettingsAction::Get),
    }
}

enum DecodedPayload {
    AppPoll(AppPoll),
    SettingsResponse(lcm_protocol::settings::SettingsResponse),
    Update(UpdateMessage),
    ImuPoll,
    Other,
}

impl DecodedPayload {
    const fn frame_kind(&self) -> FrameKind {
        match self {
            Self::Update(_) => FrameKind::Loader,
            Self::AppPoll(_) | Self::ImuPoll | Self::SettingsResponse(_) => FrameKind::App,
            Self::Other => FrameKind::None,
        }
    }
}

fn classify_payload(payload: &[u8]) -> DecodedPayload {
    if let Some(event) = lcm_protocol::update::decode_request_payload(payload) {
        return DecodedPayload::Update(event);
    }
    if let Some(poll) = classify_app_poll(payload) {
        return DecodedPayload::AppPoll(poll);
    }
    if let Some(response) = settings::decode_response_payload(payload) {
        return DecodedPayload::SettingsResponse(response);
    }
    if let [vesc_protocol::comm::COMM_GET_IMU_DATA, _, _] = payload {
        return DecodedPayload::ImuPoll;
    }
    DecodedPayload::Other
}

enum AppPoll {
    Other,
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
        [vesc_protocol::comm::COMM_GET_VALUES] => Some(AppPoll::Other),
        [
            vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE,
            _,
            _,
            _,
            _,
        ] => Some(
            if payload == vesc_protocol::telemetry::VALUES_SETUP_LCM_REQUEST {
                AppPoll::SelectiveValues
            } else {
                AppPoll::Other
            },
        ),
        _ => None,
    }
}
