//! Nonblocking UART exchange state machine for 1 kHz foreground loops.
//!
//! Callers poll [`UartSession::is_idle`] before timing-sensitive work such as
//! WS2812 bitbanging or EEPROM flushes so active ESC replies never suffer RX
//! overrun.
#![forbid(unsafe_code)]

use vesc_protocol::push_short_frame_byte;

/// Timeout (`ms`) for finishing transmission of a short request frame.
pub const TX_TIMEOUT_MS: u8 = 10;
/// Timeout (`ms`) for receiving a complete short reply frame after TX completes.
pub const RX_TIMEOUT_MS: u8 = 30;
/// Maximum consecutive RX polls per drain or tick so a flooded line cannot starve the loop.
pub const MAX_DRAIN_POLLS: u8 = 64;

/// Result of a single nonblocking UART receive poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxByte {
    /// No byte ready and no line error pending.
    Empty,
    /// One byte was read from the receive data register.
    Byte(u8),
    /// A parity, framing, noise, or overrun error occurred and was cleared.
    Error,
}

/// Hardware-independent nonblocking byte interface used by [`UartSession`].
pub trait UartPort {
    /// Attempt to enqueue one transmit byte without blocking.
    ///
    /// Returns `true` if the byte was accepted by the transmit register.
    fn try_write_byte(&mut self, byte: u8) -> bool;

    /// Poll the receiver once without blocking.
    fn poll_rx(&mut self) -> RxByte;
}

/// Compact outcome returned from [`UartSession::poll`] (3 bytes on Thumb-1 for 1-byte `K`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExchangeOutcome<K: Copy = u8> {
    /// Exchange is still in progress, or the session is idle.
    Pending,
    /// A complete short frame of `len` bytes was buffered for request `kind`.
    Frame {
        /// Caller-supplied request identifier echoed from [`UartSession::start`].
        kind: K,
        /// Total raw frame length in bytes written into `rx_buf`.
        len: u8,
    },
    /// TX or RX deadline elapsed for request `kind`; the session returned to idle.
    Timeout {
        /// Caller-supplied request identifier echoed from [`UartSession::start`].
        kind: K,
    },
}

const STATE_IDLE: u8 = 0;
const STATE_TX: u8 = 1;
const STATE_RX: u8 = 2;

/// Zero-sized mutable borrow token proving [`UartSession`] is idle.
///
/// While this token is alive, Rust's borrow checker prevents starting or
/// polling a UART exchange, guaranteeing that timing-sensitive operations
/// (WS2812 bitbanging, EEPROM flushes) cannot overlap active 115,200-baud RX.
#[derive(Debug)]
pub struct UartIdle<'a, K: Copy = u8>(core::marker::PhantomData<&'a mut UartSession<K>>);

const _: () = assert!(core::mem::size_of::<UartIdle<'_>>() == 0);
const _: () = assert!(core::mem::size_of::<Option<UartIdle<'_>>>() == 1);

impl<K: Copy> UartIdle<'static, K> {
    /// Construct a simulated idle witness for host tests and `lcm-sim`.
    #[cfg(not(target_os = "none"))]
    #[must_use]
    pub const fn simulated() -> UartIdle<'static, K> {
        UartIdle(core::marker::PhantomData)
    }
}

/// Single-owner nonblocking request/response session using wrapping 8-bit millisecond ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UartSession<K: Copy = u8> {
    tx: Option<&'static [u8]>,
    state: u8,
    pos: u8,
    started_ms: u8,
    kind: Option<K>,
}

impl<K: Copy> Default for UartSession<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy> UartSession<K> {
    /// Create an idle UART session.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tx: None,
            state: STATE_IDLE,
            pos: 0,
            started_ms: 0,
            kind: None,
        }
    }

    /// Return `true` when no TX or RX exchange is active.
    ///
    /// Bitbanged WS2812 updates and blocking EEPROM flushes should be gated on
    /// this check to avoid UART RX overrun.
    #[must_use]
    pub const fn is_idle(&self) -> bool {
        self.kind.is_none()
    }

    /// Return a zero-sized borrow witness when no UART exchange is active.
    ///
    /// Holding the returned [`UartIdle`] exclusively borrows this session,
    /// preventing [`Self::start`] or [`Self::poll`] until the idle window ends.
    #[inline]
    #[must_use]
    pub fn idle_window(&mut self) -> Option<UartIdle<'_, K>> {
        if self.is_idle() {
            Some(UartIdle(core::marker::PhantomData))
        } else {
            None
        }
    }

    /// Drain up to [`MAX_DRAIN_POLLS`] stale RX bytes or errors and begin transmitting `tx`.
    pub fn start(&mut self, port: &mut impl UartPort, tx: &'static [u8], kind: K, now_ms: u8) {
        self.drain_and_arm(port, Some(tx), kind, now_ms);
    }

    /// Begin transmitting a caller-buffered frame supplied on each [`Self::poll_frame_with_tx`].
    pub fn start_buffered(&mut self, port: &mut impl UartPort, kind: K, now_ms: u8) {
        self.drain_and_arm(port, None, kind, now_ms);
    }

    fn drain_and_arm(
        &mut self,
        port: &mut impl UartPort,
        tx: Option<&'static [u8]>,
        kind: K,
        now_ms: u8,
    ) {
        let mut remaining = MAX_DRAIN_POLLS;
        while remaining != 0 {
            match port.poll_rx() {
                RxByte::Empty => break,
                RxByte::Byte(_) | RxByte::Error => remaining -= 1,
            }
        }
        self.tx = tx;
        self.state = STATE_TX;
        self.pos = 0;
        self.started_ms = now_ms;
        self.kind = Some(kind);
    }

    /// Advance the active TX or RX exchange without blocking.
    ///
    /// Returns `None` while pending/idle, `Some((kind, 0))` on timeout, or
    /// `Some((kind, len))` when a complete short frame (`len >= 6`) is buffered.
    #[inline(never)]
    pub fn poll_frame(
        &mut self,
        port: &mut impl UartPort,
        rx_buf: &mut [u8],
        now_ms: u8,
    ) -> Option<(K, u8)> {
        self.poll_frame_with_tx(port, self.tx.unwrap_or(&[]), rx_buf, now_ms)
    }

    /// Advance the active TX or RX exchange using `tx_buf` when transmitting a
    /// session started via [`Self::start_buffered`].
    #[inline(never)]
    pub fn poll_frame_with_tx(
        &mut self,
        port: &mut impl UartPort,
        tx_buf: &[u8],
        rx_buf: &mut [u8],
        now_ms: u8,
    ) -> Option<(K, u8)> {
        let kind = self.kind?;
        let is_tx = self.state == STATE_TX;
        let limit = if is_tx { TX_TIMEOUT_MS } else { RX_TIMEOUT_MS };
        if now_ms.wrapping_sub(self.started_ms) >= limit {
            self.kind = None;
            return Some((kind, 0));
        }
        if is_tx {
            let mut pos = self.pos;
            let tx = self.tx.unwrap_or(tx_buf);
            while let Some(&byte) = tx.get(usize::from(pos)) {
                if !port.try_write_byte(byte) {
                    self.pos = pos;
                    return None;
                }
                match pos.checked_add(1) {
                    Some(next) => pos = next,
                    None => break,
                }
            }
            self.state = STATE_RX;
            self.pos = 0;
            self.started_ms = now_ms;
            return None;
        }
        let mut used_usize = usize::from(self.pos);
        let mut budget = MAX_DRAIN_POLLS;
        while budget != 0 {
            budget -= 1;
            let byte = match port.poll_rx() {
                RxByte::Empty => break,
                RxByte::Error => {
                    used_usize = 0;
                    continue;
                }
                RxByte::Byte(b) => b,
            };
            match push_short_frame_byte(rx_buf, &mut used_usize, byte, false) {
                Ok(Some(len)) => match u8::try_from(len) {
                    Ok(frame_len) => {
                        self.kind = None;
                        return Some((kind, frame_len));
                    }
                    Err(_) => used_usize = 0,
                },
                Ok(None) => {}
                Err(_) => used_usize = 0,
            }
        }
        self.pos = u8::try_from(used_usize).unwrap_or_default();
        None
    }

    /// Advance the active TX or RX exchange without blocking.
    ///
    /// Short-frame framing uses deferred CRC verification (`verify_crc = false`),
    /// matching `board::receive_short_frame` and `Module::push` so callers validate
    /// the completed frame once with `parse_short_frame`.
    pub fn poll(
        &mut self,
        port: &mut impl UartPort,
        rx_buf: &mut [u8],
        now_ms: u8,
    ) -> ExchangeOutcome<K> {
        match self.poll_frame(port, rx_buf, now_ms) {
            None => ExchangeOutcome::Pending,
            Some((kind, 0)) => ExchangeOutcome::Timeout { kind },
            Some((kind, len)) => ExchangeOutcome::Frame { kind, len },
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::collections::VecDeque;
    use std::vec::Vec;
    use vesc_protocol::{parse_short_frame, seal_short_frame};

    struct MockPort {
        tx_accept: usize,
        tx_written: Vec<u8>,
        rx_queue: VecDeque<RxByte>,
        rx_polls: usize,
    }

    impl MockPort {
        fn new(tx_accept: usize) -> Self {
            Self {
                tx_accept,
                tx_written: Vec::new(),
                rx_queue: VecDeque::new(),
                rx_polls: 0,
            }
        }
    }

    impl UartPort for MockPort {
        fn try_write_byte(&mut self, byte: u8) -> bool {
            if self.tx_accept == 0 {
                return false;
            }
            self.tx_accept -= 1;
            self.tx_written.push(byte);
            true
        }

        fn poll_rx(&mut self) -> RxByte {
            self.rx_polls += 1;
            self.rx_queue.pop_front().unwrap_or(RxByte::Empty)
        }
    }

    static REQ_FRAME: [u8; 6] = [0x02, 0x01, 0x04, 0x40, 0x84, 0x03];

    fn make_reply(payload: &[u8]) -> Vec<u8> {
        let mut frame = std::vec![0u8; payload.len() + vesc_protocol::SHORT_FRAME_OVERHEAD];
        frame[2..2 + payload.len()].copy_from_slice(payload);
        assert!(seal_short_frame(&mut frame));
        frame
    }

    #[test]
    fn buffered_reply_resumes_after_backpressure_then_returns_to_static_polls() {
        let mut port = MockPort::new(3);
        let mut uart = UartSession::new();
        let mut rx = [0; 32];
        let reply = make_reply(&[
            36, 245, b'P', b'V', 252, 17, 9, 0, 135, 31, 0, 100, 2, 5, 70,
        ]);
        uart.start_buffered(&mut port, 1, 253);
        assert_eq!(
            uart.poll_frame_with_tx(&mut port, &reply, &mut rx, 254),
            None
        );
        assert_eq!(port.tx_written, reply[..3]);
        port.tx_accept = 32;
        assert_eq!(uart.poll_frame_with_tx(&mut port, &reply, &mut rx, 0), None);
        assert_eq!(port.tx_written, reply);
        port.rx_queue
            .extend(REQ_FRAME.into_iter().map(RxByte::Byte));
        assert_eq!(
            uart.poll_frame_with_tx(&mut port, &reply, &mut rx, 1),
            Some((1, 6))
        );
        port.tx_written.clear();
        uart.start(&mut port, &REQ_FRAME, 2, 2);
        assert_eq!(uart.poll_frame_with_tx(&mut port, &reply, &mut rx, 3), None);
        assert_eq!(port.tx_written, REQ_FRAME);
    }

    #[test]
    fn outcome_fits_in_one_thumb_register() {
        assert!(core::mem::size_of::<ExchangeOutcome>() <= 4);
    }

    #[test]
    fn start_drains_stale_rx_up_to_cap() {
        let mut port = MockPort::new(16);
        for _ in 0..100 {
            port.rx_queue.push_back(RxByte::Byte(0xaa));
        }
        let mut session = UartSession::new();
        assert!(session.is_idle());
        session.start(&mut port, &REQ_FRAME, 7, 10);
        assert!(!session.is_idle());
        assert_eq!(port.rx_polls, usize::from(MAX_DRAIN_POLLS));
        assert_eq!(port.rx_queue.len(), 100 - usize::from(MAX_DRAIN_POLLS));

        // When queue has fewer stale bytes than cap, drain stops on Empty.
        let mut port2 = MockPort::new(16);
        port2.rx_queue.push_back(RxByte::Error);
        port2.rx_queue.push_back(RxByte::Byte(0x55));
        session.start(&mut port2, &REQ_FRAME, 8, 12);
        assert_eq!(port2.rx_polls, 3);
        assert!(port2.rx_queue.is_empty());
    }

    #[test]
    fn tx_timeout_handles_u8_wraparound() {
        let mut port = MockPort::new(0);
        let mut session = UartSession::new();
        let mut rx_buf = [0u8; 32];

        session.start(&mut port, &REQ_FRAME, 3, 250);
        assert!(!session.is_idle());

        // 250 -> 255 -> 3 is 9 ms (< TX_TIMEOUT_MS = 10).
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 3),
            ExchangeOutcome::Pending
        );
        assert!(!session.is_idle());

        // 250 -> 4 is 10 ms (>= TX_TIMEOUT_MS).
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 4),
            ExchangeOutcome::Timeout { kind: 3 }
        );
        assert!(session.is_idle());
    }

    #[test]
    fn rx_silence_timeout_handles_u8_wraparound() {
        let mut port = MockPort::new(REQ_FRAME.len());
        let mut session = UartSession::new();
        let mut rx_buf = [0u8; 32];

        session.start(&mut port, &REQ_FRAME, 9, 240);
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 245),
            ExchangeOutcome::Pending
        );
        assert_eq!(port.tx_written, REQ_FRAME);

        // RX phase started at 245; 245 + 29 = 18 (wrapping) is still pending.
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 18),
            ExchangeOutcome::Pending
        );
        // 245 + 30 = 19 (wrapping) triggers Timeout.
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 19),
            ExchangeOutcome::Timeout { kind: 9 }
        );
        assert!(session.is_idle());
    }

    #[test]
    fn line_error_resets_partial_frame_and_valid_frame_completes() {
        let mut port = MockPort::new(REQ_FRAME.len());
        let mut session = UartSession::new();
        let mut rx_buf = [0u8; 32];
        let reply = make_reply(&[36, 101, 24]);

        session.start(&mut port, &REQ_FRAME, 4, 0);
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 1),
            ExchangeOutcome::Pending
        );

        // Inject a partial frame followed by a line error.
        port.rx_queue.push_back(RxByte::Byte(reply[0]));
        port.rx_queue.push_back(RxByte::Byte(reply[1]));
        port.rx_queue.push_back(RxByte::Error);
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 2),
            ExchangeOutcome::Pending
        );

        // Next bytes carry a complete valid frame delivered in two chunks.
        for &b in &reply[..4] {
            port.rx_queue.push_back(RxByte::Byte(b));
        }
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 3),
            ExchangeOutcome::Pending
        );
        for &b in &reply[4..] {
            port.rx_queue.push_back(RxByte::Byte(b));
        }
        let outcome = session.poll(&mut port, &mut rx_buf, 4);
        assert_eq!(
            outcome,
            ExchangeOutcome::Frame {
                kind: 4,
                len: u8::try_from(reply.len()).unwrap(),
            }
        );
        assert!(session.is_idle());
        assert_eq!(
            parse_short_frame(&rx_buf[..reply.len()]),
            Some(&[36, 101, 24][..])
        );
    }

    #[test]
    fn idle_window_is_zero_sized() {
        assert_eq!(core::mem::size_of::<UartIdle<'_>>(), 0);
        assert_eq!(core::mem::size_of::<Option<UartIdle<'_>>>(), 1);
        let sim = UartIdle::<u8>::simulated();
        assert_eq!(core::mem::size_of_val(&sim), 0);
    }

    #[test]
    fn idle_window_tracks_session_lifecycle() {
        let mut port = MockPort::new(REQ_FRAME.len());
        let mut session = UartSession::new();
        let mut rx_buf = [0u8; 32];
        let reply = make_reply(&[36, 101, 24]);

        // Initially idle.
        assert!(session.idle_window().is_some());

        // Active TX phase blocks idle_window.
        session.start(&mut port, &REQ_FRAME, 1, 0);
        assert!(session.idle_window().is_none());

        // Still in TX when port cannot accept bytes.
        port.tx_accept = 0;
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 1),
            ExchangeOutcome::Pending
        );
        assert!(session.idle_window().is_none());

        // Transition to RX phase still blocks idle_window.
        port.tx_accept = REQ_FRAME.len();
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 2),
            ExchangeOutcome::Pending
        );
        assert!(session.idle_window().is_none());

        // Frame completion restores idle_window.
        for &b in &reply {
            port.rx_queue.push_back(RxByte::Byte(b));
        }
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 3),
            ExchangeOutcome::Frame {
                kind: 1,
                len: u8::try_from(reply.len()).unwrap(),
            }
        );
        assert!(session.idle_window().is_some());

        // TX timeout restores idle_window.
        port.tx_accept = 0;
        session.start(&mut port, &REQ_FRAME, 2, 10);
        assert!(session.idle_window().is_none());
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 10 + TX_TIMEOUT_MS),
            ExchangeOutcome::Timeout { kind: 2 }
        );
        assert!(session.idle_window().is_some());

        // RX timeout restores idle_window.
        port.tx_accept = REQ_FRAME.len();
        session.start(&mut port, &REQ_FRAME, 3, 30);
        assert!(session.idle_window().is_none());
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 31),
            ExchangeOutcome::Pending
        );
        assert!(session.idle_window().is_none());
        assert_eq!(
            session.poll(&mut port, &mut rx_buf, 31 + RX_TIMEOUT_MS),
            ExchangeOutcome::Timeout { kind: 3 }
        );
        assert!(session.idle_window().is_some());
    }
}
