//! Cohesive Rev 3 Stage 0 bridge session tracker owning staging buffer,
//! generation-bound recovery trigger, and wire status counters together.

use core::num::NonZeroU8;

use lcm_protocol::recovery::{PAGE_SIZE, RESPONSE_LEN};
use lcm_protocol::stage0::{self, Stage0PageIndex, Stage0WireEvent};

use crate::protocol::{OtaState, Stage0PageStatus};
use crate::staging::{
    ArmError as Stage0ArmError, FrameStatus as Stage0FrameStatus, SessionGen as Stage0SessionGen,
    Stage0Staging, WritePageError,
};

use super::{Stage0Snapshot, TxAction};

const UNSET_REQ_PAGE: u8 = 0xff;

/// Single owner for all Rev 3 Stage 0 session state inside [`super::BridgeState`].
pub(super) struct Stage0Session {
    staging: Stage0Staging,
    enter_gen: Option<Stage0SessionGen>,
    state: OtaState,
    pages_sent: u8,
    req_page: u8,
    req_version: u32,
    confirm_version: u32,
}

impl Stage0Session {
    pub(super) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            staging: Stage0Staging::init_in_place(),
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
            staging: Stage0Staging::new(),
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

    pub(super) fn write_page(
        &mut self,
        page: Stage0PageIndex,
        bytes: &[u8; PAGE_SIZE],
    ) -> Stage0PageStatus {
        match self.staging.write_page(page, bytes) {
            Ok(()) => Stage0PageStatus::Accepted(page),
            Err(WritePageError::NotLoading) => Stage0PageStatus::Rejected,
        }
    }

    pub(super) fn arm(&mut self, crc32: u32, crc16: u16) -> Result<(), Stage0ArmError> {
        self.staging.arm(crc32, crc16)?;
        self.state = OtaState::Armed;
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
    pub(super) fn take_enter_ota_into(&mut self, ota_reply: &mut [u8; RESPONSE_LEN]) -> TxAction {
        let Some(enter_gen) = self.enter_gen.take() else {
            return TxAction::None;
        };
        if self.staging.armed_generation() == Some(enter_gen)
            && let Some((dst, _)) =
                ota_reply.split_first_chunk_mut::<{ stage0::ENTER_OTA_FRAME.len() }>()
            && let Some(len) = u8::try_from(stage0::ENTER_OTA_FRAME.len())
                .ok()
                .and_then(NonZeroU8::new)
        {
            dst.copy_from_slice(&stage0::ENTER_OTA_FRAME);
            return TxAction::Raw { len };
        }
        TxAction::None
    }

    pub(super) fn handle_rx_event(
        &mut self,
        event: Stage0WireEvent,
        last_frame: &[u8],
        ota_reply: &mut [u8; RESPONSE_LEN],
    ) -> TxAction {
        // Any Stage 0 loader frame proves the LCM already left Stage 1;
        // cancel any pending ENTER_OTA trigger so it cannot fire after flash.
        self.enter_gen = None;
        if !self.is_armed() {
            return TxAction::None;
        }
        let Some((stage0_reply, _)) = ota_reply.split_first_chunk_mut::<{ stage0::RESPONSE_LEN }>()
        else {
            return TxAction::None;
        };
        match event {
            Stage0WireEvent::Request {
                page,
                current_version,
            } => {
                self.req_page = page.as_u8();
                self.req_version = current_version;
                if let Stage0FrameStatus::Response { generation, page } =
                    self.staging.handle_frame(last_frame, stage0_reply)
                {
                    self.state = OtaState::Sending;
                    return TxAction::Stage0Recovery { generation, page };
                }
            }
            Stage0WireEvent::Confirm { version } => {
                if let Stage0FrameStatus::Confirmed { .. } =
                    self.staging.handle_frame(last_frame, stage0_reply)
                {
                    self.state = OtaState::Done;
                    self.pages_sent = self.staging.served_count();
                    self.confirm_version = version.get();
                }
            }
        }
        TxAction::None
    }

    pub(super) fn record_sent(
        &mut self,
        generation: Stage0SessionGen,
        page: Stage0PageIndex,
        written: usize,
    ) {
        if written == stage0::RESPONSE_LEN && self.staging.record_response_sent(generation, page) {
            self.pages_sent = self.staging.served_count();
        }
    }

    pub(super) const fn snapshot(&self) -> Stage0Snapshot {
        Stage0Snapshot {
            state: self.state,
            pages_sent: self.pages_sent,
            req_page: self.req_page,
            req_version: self.req_version,
            confirm_version: self.confirm_version,
        }
    }
}
