//! Bounded UART page requests and installation confirmations.
use super::{crc::crc16, frame::RxFrame, nonzero_u32};
use hk32f030m::hal::{
    time::MillisecondTick,
    usart::{RxPoll, Uart1Ready},
};
use lcm_fw::board::TX_TIMEOUT_MS;
use lcm_protocol::update::{FRAME_PREFIX, REQUEST_LEN, RESPONSE_LEN};

const RX_TIMEOUT_MS: u32 = 150;
const MAX_DRAIN_POLLS: core::num::NonZeroU32 = nonzero_u32(64);
// 12 ticks without pre-clearing SysTick COUNTFLAG guarantees >= 10 ms between confirmations.
const CONFIRM_GAP_TICKS: u32 = 12;
// Aligned 32-bit header words for `RxFrame` (`_pad: [u8; 3]` puts `buf[1..5]` at offset 4
// and `buf[5..9]` at offset 8). `139 - 11 == 128`, so RX word 1 is `HDR_W1_TX + 128`.
const HDR_W1_TX: u32 = u32::from_le_bytes([11, FRAME_PREFIX[0], FRAME_PREFIX[1], FRAME_PREFIX[2]]);
const HDR_W1_RX_DELTA: u32 = 128;
const HDR_W2_BASE: u32 = u32::from_le_bytes([FRAME_PREFIX[3], FRAME_PREFIX[4], 0, 0]);

const _: () = {
    assert!(11 + HDR_W1_RX_DELTA == 139);
};

#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ExchangeOutcome {
    Exhausted = 0,
    Retry = 1,
    Verified = 2,
}

/// Consume one poll from `remaining`, blink the status LED, transmit one control frame
/// (`page`, `version`), then either wait `CONFIRM_GAP_TICKS` (`DONE_PAGE_INDEX`) or
/// receive & validate the 144-byte page response.
#[inline(never)]
pub(super) fn exchange(
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    frame: &mut RxFrame,
    page: u8,
    version: u32,
    remaining: &mut u32,
) -> ExchangeOutcome {
    let Some(rem) = remaining.checked_sub(1) else {
        return ExchangeOutcome::Exhausted;
    };
    *remaining = rem;
    // Write `version` while it is still live in `r2` to avoid a stack spill.
    frame.write_word::<12>(version);

    let w2 = HDR_W2_BASE | (u32::from(page) << 24);
    frame.buf[0] = 2;
    frame.write_word::<4>(HDR_W1_TX);
    frame.write_word::<8>(w2);
    let rx = &mut frame.buf;
    #[expect(unsafe_code, reason = "fixed request header")]
    // SAFETY: the request header has 11 bytes.
    let c = unsafe { crc16(0, &rx[2..13]) };
    rx[13] = (c >> 8).to_le_bytes()[0];
    rx[14] = c.to_le_bytes()[0];
    rx[15] = 3;

    // Bound the RX drain so a permanently faulted RX line cannot hang bootloader.
    uart.drain_rx(MAX_DRAIN_POLLS);

    let mut timeout = TX_TIMEOUT_MS + 2;
    let mut tx = 0usize;
    while tx < REQUEST_LEN {
        if uart.try_write_byte(rx[tx]) {
            tx += 1;
        } else {
            timeout -= u32::from(tick.tick());
            if timeout == 0 {
                return ExchangeOutcome::Exhausted;
            }
        }
    }

    // The page occupies the high byte. Only DONE (0xff) has its top bit set.
    let is_done = w2.cast_signed() < 0;
    let mut rx_timeout = if is_done {
        CONFIRM_GAP_TICKS
    } else {
        RX_TIMEOUT_MS
    };
    let mut used = 0usize;
    while used < RESPONSE_LEN {
        rx_timeout -= u32::from(tick.tick());
        if rx_timeout == 0 {
            return ExchangeOutcome::Retry;
        }
        if !is_done {
            match uart.poll_rx() {
                RxPoll::Empty => (),
                RxPoll::Error => used = 0,
                RxPoll::Byte(byte) => {
                    rx[used] = byte;
                    if used != 0 || byte == 2 {
                        used += 1;
                    }
                }
            }
        }
    }
    // `frame.buf[0]` is already guaranteed `== 2` whenever `used == RESPONSE_LEN`.
    if frame.read_word::<4>() == HDR_W1_TX + HDR_W1_RX_DELTA
        && frame.read_word::<8>() == w2
        && frame.buf[RESPONSE_LEN - 1] == 3
        && {
            #[expect(unsafe_code, reason = "fixed response header and payload")]
            // SAFETY: the response range has 141 bytes.
            unsafe {
                crc16(0, &frame.buf[2..143]) == 0
            }
        }
    {
        ExchangeOutcome::Verified
    } else {
        ExchangeOutcome::Retry
    }
}
