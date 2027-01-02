//! Bounded UART page requests and installation confirmations.
use core::{
    iter::{RepeatN, from_fn},
    num::NonZeroU32,
};

use super::frame::{FrameBuffer, RequestPage, RxFrame};
use hk32f030m::hal::{
    clock::BootPeripherals,
    usart::{RxPoll, TransmitTimeout},
};
use lcm_protocol::update::{BodyPage, ImageVersion};

const CONFIRM_COUNT: u32 = 3;
const RX_TIMEOUT_MS: NonZeroU32 = NonZeroU32::new(150).unwrap();
const TX_TIMEOUT_MS: u32 = 10;
const TX_BUDGET: NonZeroU32 = NonZeroU32::new(TX_TIMEOUT_MS + 2).unwrap();
const MAX_DRAIN_POLLS: NonZeroU32 = NonZeroU32::new(64).unwrap();
// 12 ticks without pre-clearing SysTick COUNTFLAG guarantees >= 10 ms between confirmations.
const CONFIRM_GAP_TICKS: NonZeroU32 = NonZeroU32::new(12).unwrap();

#[derive(Clone, Copy)]
pub(super) enum Request {
    Manifest(Option<ImageVersion>),
    Body(BodyPage, u32),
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
        accept: impl FnMut(&RxFrame) -> Option<T>,
    ) -> Result<(&'a RxFrame, T), TransportError> {
        let (page, version) = match request {
            Request::Manifest(version) => {
                (RequestPage::MANIFEST, version.map_or(0, ImageVersion::get))
            }
            Request::Body(page, echoed_version) => (RequestPage::body(page), echoed_version),
        };
        frame.request(*self, page, version, remaining, accept)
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

    #[inline(always)]
    pub(super) fn send(&self, bytes: &[u8]) -> Result<(), TransmitTimeout> {
        let peripherals = self.0;
        // Bound the drain so a permanently faulted RX line cannot hang the bootloader.
        peripherals.uart1.drain_rx(MAX_DRAIN_POLLS);
        peripherals
            .uart1
            .write_all_before(&peripherals.tick, bytes, TX_BUDGET)
    }

    #[inline(always)]
    pub(super) fn wait_confirmation_gap(&self) {
        let mut left = CONFIRM_GAP_TICKS.get();
        loop {
            while !self.0.tick.tick() {}
            left -= 1;
            if left == 0 {
                return;
            }
        }
    }

    /// A line error restarts frame assembly within this same receive window.
    #[inline(always)]
    pub(super) fn incoming(&self) -> impl Iterator<Item = RxPoll> + use<'hw> {
        let peripherals = self.0;
        let mut ticks_left = RX_TIMEOUT_MS;
        from_fn(move || {
            ticks_left = NonZeroU32::new(ticks_left.get() - u32::from(peripherals.tick.tick()))?;
            Some(peripherals.uart1.poll_rx())
        })
    }
}
