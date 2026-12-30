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

    /// Advance the active TX or RX exchange using a single shared buffer for both
    /// caller-buffered transmits (up to `buf_tx_len` bytes) and framed receives.
    ///
    /// Safe against aliasing because TX completes and transitions to `STATE_RX`
    /// before any byte is written into `buf`.
    #[inline(never)]
    pub fn poll_frame_shared(
        &mut self,
        port: &mut impl UartPort,
        buf: &mut [u8],
        buf_tx_len: usize,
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
            let tx = self.tx.unwrap_or_else(|| {
                let end = buf_tx_len.min(buf.len());
                &buf[..end]
            });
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
        self.poll_rx_into(port, buf, kind)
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
        self.poll_rx_into(port, rx_buf, kind)
    }

    fn poll_rx_into(
        &mut self,
        port: &mut impl UartPort,
        rx_buf: &mut [u8],
        kind: K,
    ) -> Option<(K, u8)> {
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
    use proptest::prelude::*;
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

    fn rx_byte_strategy() -> impl Strategy<Value = RxByte> {
        prop_oneof![
            2 => Just(RxByte::Empty),
            2 => Just(RxByte::Error),
            5 => any::<u8>().prop_map(RxByte::Byte),
        ]
    }

    fn non_empty_rx_byte_strategy() -> impl Strategy<Value = RxByte> {
        prop_oneof![
            2 => Just(RxByte::Error),
            5 => any::<u8>().prop_map(RxByte::Byte),
        ]
    }

    #[derive(Clone, Debug)]
    enum SessionOp {
        StartStatic { kind: u8, dt_ms: u8 },
        StartBuffered { kind: u8, dt_ms: u8 },
        Poll { tx_accept: usize, dt_ms: u8 },
        PushRx(Vec<RxByte>),
    }

    fn session_op_strategy() -> impl Strategy<Value = SessionOp> {
        prop_oneof![
            2 => (any::<u8>(), 0u8..=40).prop_map(|(kind, dt_ms)| SessionOp::StartStatic { kind, dt_ms }),
            2 => (any::<u8>(), 0u8..=40).prop_map(|(kind, dt_ms)| SessionOp::StartBuffered { kind, dt_ms }),
            5 => (0usize..=16, 0u8..=35).prop_map(|(tx_accept, dt_ms)| SessionOp::Poll { tx_accept, dt_ms }),
            3 => prop::collection::vec(rx_byte_strategy(), 0..=80).prop_map(SessionOp::PushRx),
        ]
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

        // Shared TX/RX buffer path reuses `rx` without aliasing across TX -> RX.
        port.tx_written.clear();
        port.tx_accept = 32;
        let reply_len = reply.len();
        rx[..reply_len].copy_from_slice(&reply);
        uart.start_buffered(&mut port, 3, 4);
        assert_eq!(
            uart.poll_frame_shared(&mut port, &mut rx, reply_len, 5),
            None
        );
        assert_eq!(port.tx_written, reply);
        port.rx_queue
            .extend(REQ_FRAME.into_iter().map(RxByte::Byte));
        assert_eq!(
            uart.poll_frame_shared(&mut port, &mut rx, reply_len, 6),
            Some((3, 6))
        );
    }

    #[test]
    fn outcome_fits_in_one_thumb_register() {
        assert!(core::mem::size_of::<ExchangeOutcome>() <= 4);
    }

    #[test]
    fn idle_window_is_zero_sized() {
        assert_eq!(core::mem::size_of::<UartIdle<'_>>(), 0);
        assert_eq!(core::mem::size_of::<Option<UartIdle<'_>>>(), 1);
        let sim = UartIdle::<u8>::simulated();
        assert_eq!(core::mem::size_of_val(&sim), 0);
    }

    proptest! {
        #[test]
        fn start_drains_stale_rx_up_to_cap_and_stops_on_empty(
            queue in prop::collection::vec(rx_byte_strategy(), 0..=150),
            kind in any::<u8>(),
            now_ms in any::<u8>(),
            buffered in any::<bool>(),
        ) {
            let cap = usize::from(MAX_DRAIN_POLLS);
            let mut port = MockPort::new(16);
            port.rx_queue.extend(queue.iter().copied());

            let expected_polls = match queue.iter().position(|b| *b == RxByte::Empty) {
                Some(idx) if idx < cap => idx + 1,
                _ if queue.len() >= cap => cap,
                _ => queue.len() + 1,
            };
            let expected_remaining = queue.len().saturating_sub(expected_polls);

            let mut session = UartSession::new();
            prop_assert!(session.is_idle());
            prop_assert!(session.idle_window().is_some());

            if buffered {
                session.start_buffered(&mut port, kind, now_ms);
            } else {
                session.start(&mut port, &REQ_FRAME, kind, now_ms);
            }
            prop_assert!(!session.is_idle());
            prop_assert!(session.idle_window().is_none());
            prop_assert_eq!(port.rx_polls, expected_polls);
            prop_assert_eq!(port.rx_queue.len(), expected_remaining);
        }

        #[test]
        fn tx_and_rx_timeouts_handle_full_u8_wraparound(
            start_ms in any::<u8>(),
            tx_pending_dt in 0u8..TX_TIMEOUT_MS,
            tx_timeout_dt in TX_TIMEOUT_MS..=u8::MAX,
            rx_start_dt in 0u8..TX_TIMEOUT_MS,
            rx_pending_dt in 0u8..RX_TIMEOUT_MS,
            rx_timeout_dt in RX_TIMEOUT_MS..=u8::MAX,
            kind in any::<u8>(),
            buffered in any::<bool>(),
        ) {
            let mut rx_buf = [0u8; 32];

            // TX timeout path.
            let mut tx_port = MockPort::new(0);
            let mut tx_session = UartSession::new();
            if buffered {
                tx_session.start_buffered(&mut tx_port, kind, start_ms);
                prop_assert_eq!(
                    tx_session.poll_frame_with_tx(&mut tx_port, &REQ_FRAME, &mut rx_buf, start_ms.wrapping_add(tx_pending_dt)),
                    None
                );
                prop_assert!(!tx_session.is_idle());
                prop_assert!(tx_session.idle_window().is_none());
                prop_assert_eq!(
                    tx_session.poll_frame_with_tx(&mut tx_port, &REQ_FRAME, &mut rx_buf, start_ms.wrapping_add(tx_timeout_dt)),
                    Some((kind, 0))
                );
            } else {
                tx_session.start(&mut tx_port, &REQ_FRAME, kind, start_ms);
                prop_assert_eq!(
                    tx_session.poll(&mut tx_port, &mut rx_buf, start_ms.wrapping_add(tx_pending_dt)),
                    ExchangeOutcome::Pending
                );
                prop_assert!(!tx_session.is_idle());
                prop_assert!(tx_session.idle_window().is_none());
                prop_assert_eq!(
                    tx_session.poll(&mut tx_port, &mut rx_buf, start_ms.wrapping_add(tx_timeout_dt)),
                    ExchangeOutcome::Timeout { kind }
                );
            }
            prop_assert!(tx_session.is_idle());
            prop_assert!(tx_session.idle_window().is_some());

            // RX timeout path.
            let mut rx_port = MockPort::new(REQ_FRAME.len());
            let mut rx_session = UartSession::new();
            let rx_started = start_ms.wrapping_add(rx_start_dt);
            if buffered {
                rx_session.start_buffered(&mut rx_port, kind, start_ms);
                prop_assert_eq!(
                    rx_session.poll_frame_with_tx(&mut rx_port, &REQ_FRAME, &mut rx_buf, rx_started),
                    None
                );
                prop_assert_eq!(rx_port.tx_written.as_slice(), REQ_FRAME.as_slice());
                prop_assert_eq!(
                    rx_session.poll_frame_with_tx(&mut rx_port, &REQ_FRAME, &mut rx_buf, rx_started.wrapping_add(rx_pending_dt)),
                    None
                );
                prop_assert!(rx_session.idle_window().is_none());
                prop_assert_eq!(
                    rx_session.poll_frame_with_tx(&mut rx_port, &REQ_FRAME, &mut rx_buf, rx_started.wrapping_add(rx_timeout_dt)),
                    Some((kind, 0))
                );
            } else {
                rx_session.start(&mut rx_port, &REQ_FRAME, kind, start_ms);
                prop_assert_eq!(
                    rx_session.poll(&mut rx_port, &mut rx_buf, rx_started),
                    ExchangeOutcome::Pending
                );
                prop_assert_eq!(rx_port.tx_written.as_slice(), REQ_FRAME.as_slice());
                prop_assert_eq!(
                    rx_session.poll(&mut rx_port, &mut rx_buf, rx_started.wrapping_add(rx_pending_dt)),
                    ExchangeOutcome::Pending
                );
                prop_assert!(rx_session.idle_window().is_none());
                prop_assert_eq!(
                    rx_session.poll(&mut rx_port, &mut rx_buf, rx_started.wrapping_add(rx_timeout_dt)),
                    ExchangeOutcome::Timeout { kind }
                );
            }
            prop_assert!(rx_session.is_idle());
            prop_assert!(rx_session.idle_window().is_some());
        }

        #[test]
        fn valid_frame_roundtrips_under_backpressure_line_errors_and_chunking(
            payload in prop::collection::vec(any::<u8>(), 1..=26),
            partial_prefix in 0usize..=4,
            noise in prop::collection::vec(
                any::<u8>().prop_filter("avoid accidental start byte", |&b| b != 0x02),
                0..=10,
            ),
            tx_accept_steps in prop::collection::vec(0usize..=4, 1..=12),
            rx_chunk_steps in prop::collection::vec(1usize..=8, 1..=20),
            start_ms in any::<u8>(),
            kind in any::<u8>(),
        ) {
            let reply = make_reply(&payload);
            let mut port = MockPort::new(0);
            let mut session = UartSession::new();
            let mut rx_buf = [0u8; 32];

            session.start(&mut port, &REQ_FRAME, kind, start_ms);
            prop_assert!(session.idle_window().is_none());

            // Feed TX with arbitrary backpressure chunks until TX completes.
            let mut now = start_ms;
            let mut tx_done = false;
            for &cap in tx_accept_steps.iter().cycle().take(20) {
                port.tx_accept = cap;
                let out = session.poll(&mut port, &mut rx_buf, now);
                prop_assert_eq!(out, ExchangeOutcome::Pending);
                prop_assert!(session.idle_window().is_none());
                if port.tx_written.len() == REQ_FRAME.len() {
                    tx_done = true;
                    break;
                }
            }
            if !tx_done {
                port.tx_accept = REQ_FRAME.len();
                prop_assert_eq!(session.poll(&mut port, &mut rx_buf, now), ExchangeOutcome::Pending);
            }
            prop_assert_eq!(port.tx_written.as_slice(), REQ_FRAME.as_slice());

            // Inject non-start noise, a truncated prefix of the valid frame, and a line error.
            let mut stream: Vec<RxByte> = noise.into_iter().map(RxByte::Byte).collect();
            let prefix_len = partial_prefix.min(reply.len() - 1);
            stream.extend(reply[..prefix_len].iter().copied().map(RxByte::Byte));
            stream.push(RxByte::Error);
            stream.extend(reply.iter().copied().map(RxByte::Byte));

            let mut cursor = 0usize;
            let mut completed = None;
            let mut step_idx = 0usize;
            while cursor < stream.len() && completed.is_none() {
                let chunk = rx_chunk_steps[step_idx % rx_chunk_steps.len()];
                step_idx += 1;
                let end = (cursor + chunk).min(stream.len());
                port.rx_queue.extend(stream[cursor..end].iter().copied());
                cursor = end;
                now = start_ms; // Keep within RX timeout while streaming chunks.
                match session.poll(&mut port, &mut rx_buf, now) {
                    ExchangeOutcome::Pending => {
                        prop_assert!(session.idle_window().is_none());
                    }
                    other => {
                        completed = Some(other);
                    }
                }
            }

            prop_assert_eq!(
                completed,
                Some(ExchangeOutcome::Frame {
                    kind,
                    len: u8::try_from(reply.len()).unwrap(),
                })
            );
            prop_assert!(session.is_idle());
            prop_assert!(session.idle_window().is_some());
            prop_assert_eq!(parse_short_frame(&rx_buf[..reply.len()]), Some(payload.as_slice()));
        }

        #[test]
        fn arbitrary_rx_streams_preserve_session_invariants(
            ops in prop::collection::vec(session_op_strategy(), 0..=64),
            initial_rx in prop::collection::vec(non_empty_rx_byte_strategy(), 0..=16),
        ) {
            let mut port = MockPort::new(0);
            port.rx_queue.extend(initial_rx);
            let mut session = UartSession::new();
            let mut rx_buf = [0u8; 32];
            let mut now = 0u8;
            let mut expected_kind: Option<u8> = None;

            for op in ops {
                match op {
                    SessionOp::StartStatic { kind, dt_ms } => {
                        now = now.wrapping_add(dt_ms);
                        session.start(&mut port, &REQ_FRAME, kind, now);
                        expected_kind = Some(kind);
                    }
                    SessionOp::StartBuffered { kind, dt_ms } => {
                        now = now.wrapping_add(dt_ms);
                        session.start_buffered(&mut port, kind, now);
                        expected_kind = Some(kind);
                    }
                    SessionOp::PushRx(bytes) => {
                        port.rx_queue.extend(bytes);
                    }
                    SessionOp::Poll { tx_accept, dt_ms } => {
                        now = now.wrapping_add(dt_ms);
                        port.tx_accept = tx_accept;
                        let polls_before = port.rx_polls;
                        let outcome = match session.poll_frame_with_tx(&mut port, &REQ_FRAME, &mut rx_buf, now) {
                            None => ExchangeOutcome::Pending,
                            Some((kind, 0)) => ExchangeOutcome::Timeout { kind },
                            Some((kind, len)) => ExchangeOutcome::Frame { kind, len },
                        };
                        let polls_used = port.rx_polls - polls_before;
                        prop_assert!(polls_used <= usize::from(MAX_DRAIN_POLLS));

                        match outcome {
                            ExchangeOutcome::Pending => {}
                            ExchangeOutcome::Timeout { kind } => {
                                prop_assert_eq!(expected_kind, Some(kind));
                                expected_kind = None;
                            }
                            ExchangeOutcome::Frame { kind, len } => {
                                prop_assert_eq!(expected_kind, Some(kind));
                                let len_usize = usize::from(len);
                                prop_assert!(len_usize >= 6 && len_usize <= rx_buf.len());
                                prop_assert_eq!(rx_buf[0], 0x02);
                                prop_assert_eq!(rx_buf[len_usize - 1], 0x03);
                                expected_kind = None;
                            }
                        }
                    }
                }
                prop_assert_eq!(session.is_idle(), expected_kind.is_none());
                prop_assert_eq!(session.idle_window().is_some(), session.is_idle());
            }
        }
    }
}
