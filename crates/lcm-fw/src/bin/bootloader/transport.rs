//! Bounded UART page requests and installation confirmations.
use super::{frame::RxFrame, nonzero_u32};
use hk32f030m::hal::{
    flash::FlashPage,
    time::MillisecondTick,
    usart::{RxPoll, Uart1Ready},
};
use lcm_fw::board::TX_TIMEOUT_MS;
use lcm_protocol::update::{
    BodyPage, DONE_PAGE_INDEX, ImageVersion, MANIFEST_PAGE_INDEX, REQUEST_LEN, RESPONSE_LEN,
};

const RX_TIMEOUT_MS: u32 = 150;
const MAX_DRAIN_POLLS: core::num::NonZeroU32 = nonzero_u32(64);
// 12 ticks without pre-clearing SysTick COUNTFLAG guarantees >= 10 ms between confirmations.
const CONFIRM_GAP_TICKS: u32 = 12;
const _: () = {
    // Only confirmation requests have the top bit set in the page byte.
    assert!(MANIFEST_PAGE_INDEX < 128 && DONE_PAGE_INDEX == 0xff);
};

#[derive(Clone, Copy)]
pub(super) enum Request {
    Manifest(Option<ImageVersion>),
    Body(BodyPage, u32),
    Confirm(ImageVersion),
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

/// Retry invalid frames within the caller's shared poll budget.
/// Confirmations deliberately time out after the inter-frame gap.
#[inline(always)]
pub(super) fn exchange<'a>(
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    frame: &'a mut RxFrame,
    request: Request,
    remaining: &mut u32,
) -> Option<VerifiedReply<'a>> {
    let (page, version) = match request {
        Request::Manifest(version) => (MANIFEST_PAGE_INDEX, version.map_or(0, ImageVersion::get)),
        Request::Body(page, echoed_version) => (page.as_u8(), echoed_version),
        Request::Confirm(version) => (DONE_PAGE_INDEX, version.get()),
    };
    loop {
        match exchange_wire(uart, tick, frame, page, version, remaining) {
            Outcome::Exhausted => return None,
            Outcome::Retry => continue,
            Outcome::Verified
                if matches!(request, Request::Body(..)) && frame.echoed_version() != version =>
            {
                continue;
            }
            Outcome::Verified => return Some(VerifiedReply(frame)),
        }
    }
}

#[repr(u32)]
enum Outcome {
    Exhausted,
    Retry,
    Verified,
}

/// Encode one wire request, transmit it, and wait for either the confirmation gap or a reply.
#[inline(never)]
fn exchange_wire(
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    frame: &mut RxFrame,
    page: u8,
    version: u32,
    remaining: &mut u32,
) -> Outcome {
    let Some(rem) = remaining.checked_sub(1) else {
        return Outcome::Exhausted;
    };
    *remaining = rem;
    let request_bytes = frame.prepare_request(page, version);

    // Bound the RX drain so a permanently faulted RX line cannot hang bootloader.
    uart.drain_rx(MAX_DRAIN_POLLS);

    let mut timeout = TX_TIMEOUT_MS + 2;
    let mut tx = 0usize;
    while tx < REQUEST_LEN {
        if uart.try_write_byte(request_bytes[tx]) {
            tx += 1;
        } else {
            timeout -= u32::from(tick.tick());
            if timeout == 0 {
                return Outcome::Exhausted;
            }
        }
    }

    // Only confirmations use a page with the high bit set.
    let confirm = (u32::from(page) << 24).cast_signed() < 0;
    let mut rx_timeout = if confirm {
        CONFIRM_GAP_TICKS
    } else {
        RX_TIMEOUT_MS
    };
    let mut used = 0usize;
    while used < RESPONSE_LEN {
        rx_timeout -= u32::from(tick.tick());
        if rx_timeout == 0 {
            return Outcome::Retry;
        }
        if !confirm {
            match uart.poll_rx() {
                RxPoll::Empty => (),
                RxPoll::Error => used = 0,
                RxPoll::Byte(byte) => used = frame.push_response_byte(used, byte),
            }
        }
    }
    // The receive cursor reaches the full length only after accepting the start marker.
    if frame.has_valid_response(page) {
        Outcome::Verified
    } else {
        Outcome::Retry
    }
}
