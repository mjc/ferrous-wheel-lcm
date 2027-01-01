//! Cohesive firmware update bridge session tracker owning staging and wire status.

use lcm_protocol::PAGE_SIZE;
use lcm_protocol::update::{self, Message, PageIndex};

use crate::MAX_TX_CHUNK;
use crate::protocol::PageStatus;
use crate::staging::{ArmError, FrameStatus, SessionGen, StagedImage, WritePageError};

use super::{TxAction, UpdateSnapshot};

/// Single owner for firmware update session state inside [`super::BridgeState`].
pub(super) struct UpdateSession {
    staging: StagedImage,
}

impl UpdateSession {
    pub(super) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            staging: StagedImage::init_in_place(),
        })
    }

    #[cfg(test)]
    pub(super) const fn new() -> Self {
        Self {
            staging: StagedImage::new(),
        }
    }

    pub(super) const fn is_armed(&self) -> bool {
        self.staging.armed_generation().is_some()
    }

    pub(super) const fn state(&self) -> crate::protocol::OtaState {
        self.staging.state()
    }

    #[cfg(test)]
    pub(super) fn begin(&mut self) {
        self.staging.begin();
    }

    pub(super) fn begin_bound(&mut self, version: u32, crc16: u16) -> bool {
        self.staging.begin_bound(version, crc16)
    }

    pub(super) fn write_page(&mut self, page: PageIndex, bytes: &[u8; PAGE_SIZE]) -> PageStatus {
        match self.staging.write_page(page, bytes) {
            Ok(()) => PageStatus::Accepted(page),
            Err(WritePageError::NotLoading) => PageStatus::Rejected,
        }
    }

    pub(super) fn arm(&mut self, crc16: u16) -> Result<(), ArmError> {
        self.staging.arm(crc16)
    }

    pub(super) fn arm_fallback(
        &mut self,
        image: &'static [u8; update::APP_SLOT_SIZE],
        crc16: u16,
    ) -> Result<(), ArmError> {
        self.staging.arm_fallback(image, crc16)
    }

    pub(super) fn reset(&mut self) {
        self.staging.reset();
    }

    pub(super) fn queue_enter_ota(&mut self) -> bool {
        self.staging.queue_enter_ota()
    }

    /// Consume a queued `ENTER_OTA` frame if it still matches the armed session.
    pub(super) fn take_enter_ota(&mut self) -> bool {
        self.staging.take_enter_ota()
    }

    pub(super) fn handle_rx_event(
        &mut self,
        event: Message,
        ota_reply: &mut [u8; MAX_TX_CHUNK],
    ) -> TxAction {
        self.staging.cancel_enter_ota();
        match self.staging.handle_event(event, ota_reply) {
            FrameStatus::Response { generation, page } => TxAction::SendPage { generation, page },
            FrameStatus::Confirmed { .. } | FrameStatus::Ignored => TxAction::None,
        }
    }

    pub(super) fn record_sent(&mut self, generation: SessionGen, page: PageIndex, written: u16) {
        if usize::from(written) == update::RESPONSE_LEN {
            let _ = self.staging.record_response_sent(generation, page);
        }
    }

    pub(super) const fn snapshot(&self) -> UpdateSnapshot {
        let (state, pages_sent, req_page, req_version, confirm_version) = self.staging.status();
        UpdateSnapshot {
            state,
            pages_sent,
            req_page,
            req_version,
            confirm_version,
        }
    }
}
