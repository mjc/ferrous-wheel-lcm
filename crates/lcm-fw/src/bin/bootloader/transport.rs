//! Bounded UART page requests and installation confirmations.
use core::iter::{RepeatN, from_fn};

use super::{
    frame::{FrameBuffer, RequestPage, RxFrame},
    nonzero_u32,
};
use hk32f030m::hal::{
    clock::BootPeripherals,
    flash::FlashPage,
    usart::{RxPoll, TransmitTimeout},
};
use lcm_fw::board::TX_TIMEOUT_MS;
use lcm_protocol::update::{BodyPage, ImageVersion};

const CONFIRM_COUNT: u32 = 3;
const RX_TIMEOUT_MS: u32 = 150;
const TX_BUDGET: core::num::NonZeroU32 = nonzero_u32(TX_TIMEOUT_MS + 2);
const MAX_DRAIN_POLLS: core::num::NonZeroU32 = nonzero_u32(64);
// 12 ticks without pre-clearing SysTick COUNTFLAG guarantees >= 10 ms between confirmations.
const CONFIRM_GAP_TICKS: u32 = 12;

#[derive(Clone, Copy)]
pub(super) enum Request {
    Manifest(Option<ImageVersion>),
    Body(BodyPage, u32),
}

/// Only an intact reply with the requested header can expose a page.
pub(super) struct VerifiedReply<'a>(&'a RxFrame);

impl<'a> VerifiedReply<'a> {
    pub(super) fn data(&self) -> &'a FlashPage {
        self.0.data()
    }

    pub(super) fn echoed_version(&self) -> u32 {
        self.0.echoed_version()
    }
}

#[derive(Debug)]
pub(super) enum TransportError {
    TransmitTimeout,
    Exhausted,
}

#[derive(Clone, Copy)]
pub(super) struct Transport<'a>(pub(super) &'a BootPeripherals);

impl<'hw> Transport<'hw> {
    /// Retry invalid frames within the caller's shared poll budget.
    #[inline(always)]
    pub(super) fn request<'a, T>(
        &self,
        frame: &'a mut FrameBuffer,
        request: Request,
        remaining: &mut RepeatN<()>,
        mut accept: impl FnMut(VerifiedReply<'_>) -> Option<T>,
    ) -> Result<(&'a RxFrame, T), TransportError> {
        let (page, version) = match request {
            Request::Manifest(version) => {
                (RequestPage::MANIFEST, version.map_or(0, ImageVersion::get))
            }
            Request::Body(page, echoed_version) => (RequestPage::body(page), echoed_version),
        };
        frame.request(*self, page, version, remaining, |reply| {
            accept(VerifiedReply(reply))
        })
    }

    pub(super) fn receive_page<'a>(
        &self,
        frame: &'a mut FrameBuffer,
        page: BodyPage,
        version: u32,
        remaining: &mut RepeatN<()>,
    ) -> Result<&'a RxFrame, TransportError> {
        let (reply, ()) =
            self.request(frame, Request::Body(page, version), remaining, |reply| {
                (reply.echoed_version() == version).then_some(())
            })?;
        Ok(reply)
    }

    /// Send up to three completion frames, with a gap after each successful send.
    pub(super) fn send_confirmations(&self, frame: &mut FrameBuffer, version: ImageVersion) {
        let _ = (0..CONFIRM_COUNT).all(|_| frame.confirm(*self, version.get()));
    }

    /// Pace a confirmation or open a single receive window after transmission.
    #[inline(always)]
    pub(super) fn send(
        &self,
        bytes: &[u8],
        confirmation: bool,
    ) -> Result<Option<impl Iterator<Item = RxPoll> + use<'hw>>, TransmitTimeout> {
        let peripherals = self.0;
        // Bound the drain so a permanently faulted RX line cannot hang the bootloader.
        peripherals.uart1.drain_rx(MAX_DRAIN_POLLS);
        peripherals
            .uart1
            .write_all_before(&peripherals.tick, bytes, TX_BUDGET)?;
        if confirmation {
            for _ in 0..CONFIRM_GAP_TICKS {
                while !peripherals.tick.tick() {}
            }
            return Ok(None);
        }

        let mut ticks_left = nonzero_u32(RX_TIMEOUT_MS);
        Ok(Some(from_fn(move || {
            ticks_left =
                core::num::NonZeroU32::new(ticks_left.get() - u32::from(peripherals.tick.tick()))?;
            Some(peripherals.uart1.poll_rx())
        })))
    }
}
