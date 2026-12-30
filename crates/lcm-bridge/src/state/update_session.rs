//! Cohesive firmware update bridge session tracker owning staging buffer,
//! generation-bound recovery trigger, and wire status counters together.

use core::num::NonZeroU8;

use crate::MAX_TX_CHUNK;
use lcm_protocol::PAGE_SIZE;
use lcm_protocol::update::{self, Message, PageIndex};

use crate::protocol::{OtaState, PageStatus};
use crate::staging::{ArmError, FrameStatus, SessionGen, StagedImage, WritePageError};

use super::{TxAction, UpdateSnapshot};

const UNSET_REQ_PAGE: u8 = 0xff;

/// Single owner for all firmware update session state inside [`super::BridgeState`].
pub(super) struct UpdateSession {
    staging: StagedImage,
    enter_gen: Option<SessionGen>,
    state: OtaState,
    pages_sent: u8,
    req_page: u8,
    req_version: u32,
    confirm_version: u32,
}

impl UpdateSession {
    pub(super) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            staging: StagedImage::init_in_place(),
            enter_gen: None,
            state: OtaState::Idle,
            pages_sent: 0,
            req_page: UNSET_REQ_PAGE,
            req_version: 0,
            confirm_version: 0,
        })
    }

    #[cfg(test)]
    pub(super) const fn new() -> Self {
        Self {
            staging: StagedImage::new(),
            enter_gen: None,
            state: OtaState::Idle,
            pages_sent: 0,
            req_page: UNSET_REQ_PAGE,
            req_version: 0,
            confirm_version: 0,
        }
    }

    pub(super) const fn is_armed(&self) -> bool {
        self.staging.armed_generation().is_some()
    }

    pub(super) fn begin(&mut self) {
        self.staging.begin();
        self.enter_gen = None;
        self.state = OtaState::Loading;
        self.pages_sent = 0;
        self.req_page = UNSET_REQ_PAGE;
        self.req_version = 0;
        self.confirm_version = 0;
    }

    pub(super) fn write_page(&mut self, page: PageIndex, bytes: &[u8; PAGE_SIZE]) -> PageStatus {
        match self.staging.write_page(page, bytes) {
            Ok(()) => PageStatus::Accepted(page),
            Err(WritePageError::NotLoading) => PageStatus::Rejected,
        }
    }

    pub(super) fn arm(&mut self, crc16: u16) -> Result<(), ArmError> {
        self.staging.arm(crc16)?;
        self.state = OtaState::Armed;
        Ok(())
    }

    pub(super) fn arm_fallback(
        &mut self,
        image: &'static [u8; update::APP_SLOT_SIZE],
        crc16: u16,
    ) -> Result<(), ArmError> {
        self.staging.arm_fallback(image, crc16)?;
        self.enter_gen = None;
        self.state = OtaState::Armed;
        self.pages_sent = 0;
        self.req_page = UNSET_REQ_PAGE;
        self.req_version = 0;
        self.confirm_version = 0;
        Ok(())
    }

    pub(super) fn reset(&mut self) {
        self.staging.reset();
        self.enter_gen = None;
        self.state = OtaState::Idle;
        self.pages_sent = 0;
        self.req_page = UNSET_REQ_PAGE;
        self.req_version = 0;
        self.confirm_version = 0;
    }

    pub(super) fn queue_enter_ota(&mut self) -> bool {
        let Some(generation) = self.staging.armed_generation() else {
            return false;
        };
        self.enter_gen = Some(generation);
        true
    }

    /// Consume a queued `ENTER_OTA` frame if it still matches the armed session.
    pub(super) fn take_enter_ota_into(&mut self, ota_reply: &mut [u8; MAX_TX_CHUNK]) -> TxAction {
        let Some(enter_gen) = self.enter_gen.take() else {
            return TxAction::None;
        };
        if self.staging.armed_generation() == Some(enter_gen)
            && let Some((dst, _)) =
                ota_reply.split_first_chunk_mut::<{ update::ENTER_OTA_FRAME.len() }>()
            && let Some(len) = u8::try_from(update::ENTER_OTA_FRAME.len())
                .ok()
                .and_then(NonZeroU8::new)
        {
            *dst = update::ENTER_OTA_FRAME;
            return TxAction::Raw { len };
        }
        TxAction::None
    }

    pub(super) fn handle_rx_event(
        &mut self,
        event: Message,
        payload: &[u8],
        ota_reply: &mut [u8; MAX_TX_CHUNK],
    ) -> TxAction {
        // Any bootloader frame proves the LCM already left the app;
        // cancel any pending ENTER_OTA trigger so it cannot fire after flash.
        self.enter_gen = None;
        if !self.is_armed() {
            return TxAction::None;
        }
        let Some((update_reply, _)) = ota_reply.split_first_chunk_mut::<{ update::RESPONSE_LEN }>()
        else {
            return TxAction::None;
        };
        if let Message::Request {
            page,
            current_version,
        } = event
        {
            self.req_page = page.as_u8();
            self.req_version = current_version;
        }
        match self.staging.handle_payload(payload, event, update_reply) {
            FrameStatus::Response { generation, page } => {
                self.state = OtaState::Sending;
                TxAction::SendPage { generation, page }
            }
            FrameStatus::Confirmed { .. } => {
                self.state = OtaState::Done;
                self.pages_sent = self.staging.served_count();
                if let Message::Confirm { version } = event {
                    self.confirm_version = version.get();
                }
                TxAction::None
            }
            FrameStatus::Ignored => TxAction::None,
        }
    }

    pub(super) fn record_sent(&mut self, generation: SessionGen, page: PageIndex, written: usize) {
        if written == update::RESPONSE_LEN && self.staging.record_response_sent(generation, page) {
            self.pages_sent = self.staging.served_count();
        }
    }

    pub(super) const fn snapshot(&self) -> UpdateSnapshot {
        UpdateSnapshot {
            state: self.state,
            pages_sent: self.pages_sent,
            req_page: self.req_page,
            req_version: self.req_version,
            confirm_version: self.confirm_version,
        }
    }
}
