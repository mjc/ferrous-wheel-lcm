//! Bounded UART page requests and installation confirmations.
use super::{
    frame::{RequestPage, RxFrame},
    nonzero_u32,
};
use hk32f030m::hal::{
    flash::FlashPage,
    time::MillisecondTick,
    usart::{RxPoll, Uart1Ready},
};
use lcm_fw::board::TX_TIMEOUT_MS;
use lcm_protocol::update::{BodyPage, ImageVersion, REQUEST_LEN, RESPONSE_LEN};

const CONFIRM_COUNT: u32 = 3;
const RX_TIMEOUT_MS: u32 = 150;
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

/// Retry invalid frames within the caller's shared poll budget.
#[inline(always)]
pub(super) fn exchange<'a>(
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    frame: &'a mut RxFrame,
    request: Request,
    remaining: &mut u32,
) -> Option<VerifiedReply<'a>> {
    let (page, version) = match request {
        Request::Manifest(version) => (RequestPage::MANIFEST, version.map_or(0, ImageVersion::get)),
        Request::Body(page, echoed_version) => (RequestPage::body(page), echoed_version),
    };
    loop {
        match drive_wire(uart, tick, frame, page, version, remaining) {
            WireProgress::Stop => return None,
            WireProgress::NextFrame => continue,
            WireProgress::PageReady
                if matches!(request, Request::Body(..)) && frame.echoed_version() != version =>
            {
                continue;
            }
            WireProgress::PageReady => return Some(VerifiedReply(frame)),
        }
    }
}

/// Send up to three completion frames, with a gap after each successful send.
pub(super) fn send_confirmations(
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    frame: &mut RxFrame,
    version: ImageVersion,
) {
    let mut remaining = CONFIRM_COUNT;
    while drive_wire(
        uart,
        tick,
        frame,
        RequestPage::CONFIRMATION,
        version.get(),
        &mut remaining,
    ) == WireProgress::NextFrame
    {}
}

#[derive(PartialEq, Eq)]
enum ExpectedReply {
    None,
    Page,
}

#[derive(PartialEq, Eq)]
#[repr(u32)]
enum WireProgress {
    Stop,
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
    remaining: &mut u32,
) -> WireProgress {
    let Some(rem) = remaining.checked_sub(1) else {
        return WireProgress::Stop;
    };
    *remaining = rem;
    let page = page.header();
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
                return WireProgress::Stop;
            }
        }
    }

    let reply = if page.is_confirmation() {
        ExpectedReply::None
    } else {
        ExpectedReply::Page
    };
    let mut ticks_left = match reply {
        ExpectedReply::None => CONFIRM_GAP_TICKS,
        ExpectedReply::Page => RX_TIMEOUT_MS,
    };
    let mut used = 0usize;
    loop {
        // Accept a complete page before charging another tick to its deadline.
        if used >= RESPONSE_LEN {
            break;
        }
        ticks_left -= u32::from(tick.tick());
        if ticks_left == 0 {
            return WireProgress::NextFrame;
        }
        if reply == ExpectedReply::Page {
            match uart.poll_rx() {
                RxPoll::Empty => (),
                RxPoll::Error => used = 0,
                RxPoll::Byte(byte) => used = frame.push_response_byte(used, byte),
            }
        }
    }
    // The receive cursor reaches the full length only after accepting the start marker.
    if frame.has_valid_response(page) {
        WireProgress::PageReady
    } else {
        WireProgress::NextFrame
    }
}
