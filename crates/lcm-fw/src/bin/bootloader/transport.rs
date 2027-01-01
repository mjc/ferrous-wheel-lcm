//! Bounded UART page requests and installation confirmations.
use core::iter::{RepeatN, from_fn};

use super::{
    frame::{RequestPage, RxFrame},
    nonzero_u32,
};
use hk32f030m::hal::{
    clock::BootPeripherals, flash::FlashPage, time::MillisecondTick, usart::Uart1Ready,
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

pub(super) struct Transport<'a>(pub(super) &'a BootPeripherals);

impl Transport<'_> {
    /// Retry invalid frames within the caller's shared poll budget.
    #[inline(always)]
    pub(super) fn request<T>(
        &self,
        frame: &mut RxFrame,
        request: Request,
        remaining: &mut RepeatN<()>,
        mut accept: impl FnMut(VerifiedReply<'_>) -> Option<T>,
    ) -> Result<T, TransportError> {
        let (page, version) = match request {
            Request::Manifest(version) => {
                (RequestPage::MANIFEST, version.map_or(0, ImageVersion::get))
            }
            Request::Body(page, echoed_version) => (RequestPage::body(page), echoed_version),
        };
        remaining
            .find_map(
                |()| match drive_wire(&self.0.uart1, &self.0.tick, frame, page, version) {
                    WireProgress::TransmitTimeout => Some(Err(TransportError::TransmitTimeout)),
                    WireProgress::NextFrame => None,
                    WireProgress::PageReady => accept(VerifiedReply(frame)).map(Ok),
                },
            )
            .unwrap_or(Err(TransportError::Exhausted))
    }

    pub(super) fn receive_page<'a>(
        &self,
        frame: &'a mut RxFrame,
        page: BodyPage,
        version: u32,
        remaining: &mut RepeatN<()>,
    ) -> Result<&'a RxFrame, TransportError> {
        self.request(frame, Request::Body(page, version), remaining, |reply| {
            (reply.echoed_version() == version).then_some(())
        })?;
        Ok(frame)
    }

    /// Send up to three completion frames, with a gap after each successful send.
    pub(super) fn send_confirmations(&self, frame: &mut RxFrame, version: ImageVersion) {
        let _ = (0..CONFIRM_COUNT)
            .map(|_| {
                drive_wire(
                    &self.0.uart1,
                    &self.0.tick,
                    frame,
                    RequestPage::CONFIRMATION,
                    version.get(),
                )
            })
            .all(|progress| progress != WireProgress::TransmitTimeout);
    }
}

#[derive(PartialEq, Eq)]
#[repr(u32)]
enum WireProgress {
    TransmitTimeout,
    /// The reply window or confirmation gap elapsed, or a frame was rejected.
    NextFrame,
    PageReady,
}

/// Send one frame, then pace a confirmation or validate a page reply.
#[inline(never)]
fn drive_wire(
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    frame: &mut RxFrame,
    page: RequestPage,
    version: u32,
) -> WireProgress {
    let page = page.header();
    let request_bytes = frame.prepare_request(page, version);

    // Bound the RX drain so a permanently faulted RX line cannot hang bootloader.
    uart.drain_rx(MAX_DRAIN_POLLS);

    if uart
        .write_all_before(tick, request_bytes, TX_BUDGET)
        .is_err()
    {
        return WireProgress::TransmitTimeout;
    }

    if page.is_confirmation() {
        for _ in 0..CONFIRM_GAP_TICKS {
            while !tick.tick() {}
        }
        return WireProgress::NextFrame;
    }

    let mut ticks_left = RX_TIMEOUT_MS;
    let incoming = from_fn(|| {
        if tick.tick() {
            ticks_left = ticks_left.checked_sub(1)?;
        }
        (ticks_left != 0).then(|| uart.poll_rx())
    });
    let full = frame.read_response(incoming);
    if full && frame.has_valid_response(page) {
        WireProgress::PageReady
    } else {
        WireProgress::NextFrame
    }
}
