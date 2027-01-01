//! Bounded UART page requests and installation confirmations.
use core::iter::{RepeatN, from_fn, repeat_n};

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

const CONFIRM_COUNT: usize = 3;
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
    remaining: &mut RepeatN<()>,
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
    // Each send takes one item from the three-frame budget.
    let mut remaining = repeat_n((), CONFIRM_COUNT);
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
    remaining: &mut RepeatN<()>,
) -> WireProgress {
    if remaining.next().is_none() {
        return WireProgress::Stop;
    }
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

    if page.is_confirmation() {
        for _ in 0..CONFIRM_GAP_TICKS {
            while !tick.tick() {}
        }
        return WireProgress::NextFrame;
    }

    let mut ticks_left = RX_TIMEOUT_MS;
    let mut polls = from_fn(|| {
        if tick.tick() {
            ticks_left = ticks_left.checked_sub(1)?;
        }
        (ticks_left != 0).then(|| uart.poll_rx())
    });
    // An error discards the partial frame. A complete frame ends the poll stream.
    let mut used = 0;
    let full = polls.any(|event| {
        used = match event {
            RxPoll::Empty => used,
            RxPoll::Error => 0,
            RxPoll::Byte(byte) => frame.push_response_byte(used, byte),
        };
        used >= RESPONSE_LEN
    });
    if !full {
        return WireProgress::NextFrame;
    }
    // The receive cursor reaches the full length only after accepting the start marker.
    if frame.has_valid_response(page) {
        WireProgress::PageReady
    } else {
        WireProgress::NextFrame
    }
}
