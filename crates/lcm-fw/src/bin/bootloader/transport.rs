//! Bounded UART page requests and installation confirmations.
use core::iter::{RepeatN, from_fn};

use super::{
    frame::{FrameBuffer, RequestPage, RxFrame},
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
        let value = remaining
            .find_map(
                |()| match drive_wire(&self.0.uart1, &self.0.tick, frame, page, version) {
                    WireProgress::TransmitTimeout => Some(Err(TransportError::TransmitTimeout)),
                    WireProgress::NextFrame => None,
                    WireProgress::PageReady => {
                        #[expect(unsafe_code, reason = "PageReady certifies this response")]
                        // SAFETY: drive_wire just checked this complete response.
                        let reply = unsafe { frame.received() };
                        accept(VerifiedReply(reply)).map(Ok)
                    }
                },
            )
            .unwrap_or(Err(TransportError::Exhausted))?;
        #[expect(
            unsafe_code,
            reason = "only a complete accepted response stops the iterator successfully"
        )]
        // SAFETY: The iterator stops on the accepted frame, before any further writes.
        let reply = unsafe { frame.received() };
        Ok((reply, value))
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
        let _ = (0..CONFIRM_COUNT).all(|_| {
            !matches!(
                drive_wire(
                    &self.0.uart1,
                    &self.0.tick,
                    frame,
                    RequestPage::CONFIRMATION,
                    version.get(),
                ),
                WireProgress::TransmitTimeout
            )
        });
    }
}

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
    frame: &mut FrameBuffer,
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

    let mut ticks_left = nonzero_u32(RX_TIMEOUT_MS);
    let incoming = from_fn(|| {
        ticks_left = core::num::NonZeroU32::new(ticks_left.get() - u32::from(tick.tick()))?;
        Some(uart.poll_rx())
    });
    if frame
        .read_response(incoming)
        .is_some_and(|reply| reply.has_valid_response(page))
    {
        WireProgress::PageReady
    } else {
        WireProgress::NextFrame
    }
}
