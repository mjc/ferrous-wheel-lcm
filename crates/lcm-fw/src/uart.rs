//! Nonblocking UART exchange state machine for 1 kHz foreground loops.
//!
//! Callers poll [`UartSession::is_idle`] before timing-sensitive work such as
//! ADC scans, WS2812 bitbanging or EEPROM flushes so active ESC replies never suffer RX
//! overrun.
#![forbid(unsafe_code)]

use core::num::NonZeroU8;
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

// An absent request already denotes idle. Only active exchanges have a phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Tx,
    Rx,
}

// Only a terminal event retires the request and resolves its reply tag.
enum Completion {
    Timeout,
    Received(NonZeroU8),
}

/// Zero-sized mutable borrow token proving [`UartSession`] is idle.
///
/// While this token is alive, Rust's borrow checker prevents starting or
/// polling a UART exchange, guaranteeing that timing-sensitive operations
/// (ADC scans, WS2812 bitbanging, EEPROM flushes) cannot overlap active 115,200-baud RX.
#[derive(Debug)]
pub struct UartIdle<'a, K: Copy = u8>(core::marker::PhantomData<&'a mut K>);

const _: () = assert!(core::mem::size_of::<UartIdle<'_>>() == 0);
const _: () = assert!(core::mem::size_of::<Option<UartIdle<'_>>>() == 1);

impl<K: Copy> UartIdle<'static, K> {
    /// Construct a simulated idle witness for host tests and `lcm-sim`.
    #[cfg(not(target_os = "none"))]
    #[must_use]
    pub const fn simulated() -> Self {
        Self(core::marker::PhantomData)
    }
}

/// Resolve the outgoing bytes and the reply tag from one session value.
/// A buffered request borrows the caller's shared TX/RX buffer during TX.
pub trait UartRequest: Copy {
    /// Response category delivered to the application.
    type Kind: Copy;
    /// Static TX bytes, or `None` for a caller-buffered transmission.
    fn frame(self) -> Option<&'static [u8]>;
    /// Resolve the reply tag once, when the frame completes or times out.
    fn kind(self) -> Self::Kind;
}

/// General-purpose caller-supplied frame and response tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<K> {
    tx: Option<&'static [u8]>,
    kind: K,
}

impl<K: Copy> UartRequest for Frame<K> {
    type Kind = K;
    fn frame(self) -> Option<&'static [u8]> {
        self.tx
    }
    fn kind(self) -> K {
        self.kind
    }
}

/// Single-owner nonblocking request/response session using wrapping 8-bit millisecond ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UartSession<K: Copy = u8, R: UartRequest<Kind = K> = Frame<K>> {
    request: Option<R>,
    phase: Phase,
    pos: u8,
    started_ms: u8,
}

impl<K: Copy, R: UartRequest<Kind = K>> Default for UartSession<K, R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy, R: UartRequest<Kind = K>> UartSession<K, R> {
    /// Create an idle UART session.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            request: None,
            phase: Phase::Tx,
            pos: 0,
            started_ms: 0,
        }
    }

    /// Return `true` when no TX or RX exchange is active.
    ///
    /// Bitbanged WS2812 updates and blocking EEPROM flushes should be gated on
    /// this check to avoid UART RX overrun.
    #[must_use]
    pub const fn is_idle(&self) -> bool {
        self.request.is_none()
    }

    /// Return a zero-sized borrow witness when no UART exchange is active.
    ///
    /// Holding the returned [`UartIdle`] exclusively borrows this session,
    /// preventing [`Self::begin`] or [`Self::poll_frame_shared`] until the idle window ends.
    #[inline]
    #[must_use]
    pub fn idle_window(&mut self) -> Option<UartIdle<'_, K>> {
        if self.is_idle() {
            Some(UartIdle(core::marker::PhantomData))
        } else {
            None
        }
    }

    /// Tick a periodic task, keeping it due until the first idle millisecond.
    #[inline]
    #[must_use]
    pub fn idle_when_due<const PERIOD: u8>(
        &mut self,
        divider: &mut crate::divider::Divider<PERIOD>,
    ) -> Option<UartIdle<'_, K>> {
        let idle = self.idle_window();
        if divider.tick_when(idle.is_some()) {
            idle
        } else {
            None
        }
    }

    /// Drain up to [`MAX_DRAIN_POLLS`] stale RX bytes or errors and arm a request.
    pub fn begin(&mut self, port: &mut impl UartPort, request: R, now_ms: u8) {
        let mut remaining = MAX_DRAIN_POLLS;
        while remaining != 0 {
            match port.poll_rx() {
                RxByte::Empty => break,
                RxByte::Byte(_) | RxByte::Error => remaining -= 1,
            }
        }
        self.phase = Phase::Tx;
        self.pos = 0;
        self.started_ms = now_ms;
        self.request = Some(request);
    }

    /// Advance the active TX or RX exchange using a single shared buffer for both
    /// caller-buffered transmits (up to `buf_tx_len` bytes) and framed receives.
    ///
    /// Safe against aliasing because TX completes and transitions to `Phase::Rx`
    /// before any byte is written into `buf`.
    #[inline(always)]
    pub fn poll_frame_shared(
        &mut self,
        port: &mut impl UartPort,
        buf: &mut [u8],
        buf_tx_len: usize,
        now_ms: u8,
    ) -> Option<(K, Option<NonZeroU8>)> {
        let request = self.request?;
        let completion = self.poll_active(port, buf, buf_tx_len, now_ms, request)?;
        self.request = None;
        let len = match completion {
            Completion::Timeout => None,
            Completion::Received(len) => Some(len),
        };
        Some((request.kind(), len))
    }

    #[inline(never)]
    fn poll_active(
        &mut self,
        port: &mut impl UartPort,
        buf: &mut [u8],
        buf_tx_len: usize,
        now_ms: u8,
        request: R,
    ) -> Option<Completion> {
        let is_tx = self.phase == Phase::Tx;
        let limit = if is_tx { TX_TIMEOUT_MS } else { RX_TIMEOUT_MS };
        if now_ms.wrapping_sub(self.started_ms) >= limit {
            return Some(Completion::Timeout);
        }
        if is_tx {
            let mut pos = self.pos;
            let tx = request.frame().unwrap_or_else(|| {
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
            self.phase = Phase::Rx;
            self.pos = 0;
            self.started_ms = now_ms;
            return None;
        }
        self.poll_rx_into(port, buf).map(Completion::Received)
    }

    fn poll_rx_into(&mut self, port: &mut impl UartPort, rx_buf: &mut [u8]) -> Option<NonZeroU8> {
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
                        return NonZeroU8::new(frame_len);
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
}

impl<K: Copy> UartSession<K> {
    /// Start a static frame with a caller-supplied reply tag.
    pub fn start(&mut self, port: &mut impl UartPort, tx: &'static [u8], kind: K, now_ms: u8) {
        self.begin(port, Frame { tx: Some(tx), kind }, now_ms);
    }

    /// Start a frame stored in the shared TX/RX buffer.
    pub fn start_buffered(&mut self, port: &mut impl UartPort, kind: K, now_ms: u8) {
        self.begin(port, Frame { tx: None, kind }, now_ms);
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

    #[test]
    fn reply_tag_is_resolved_once_only_on_completion_or_timeout() {
        use core::cell::Cell;

        #[derive(Clone, Copy)]
        struct Counted<'a>(&'a Cell<u8>);

        impl UartRequest for Counted<'_> {
            type Kind = u8;

            fn frame(self) -> Option<&'static [u8]> {
                Some(&REQ_FRAME)
            }

            fn kind(self) -> u8 {
                self.0.set(self.0.get() + 1);
                7
            }
        }

        let calls = Cell::new(0);
        let mut port = MockPort::new(2 * REQ_FRAME.len());
        let mut uart = UartSession::new();
        let mut buf = [0; 32];
        uart.begin(&mut port, Counted(&calls), 0);
        for now in 0..4 {
            assert_eq!(uart.poll_frame_shared(&mut port, &mut buf, 0, now), None);
        }
        assert_eq!(calls.get(), 0);
        port.rx_queue.extend(REQ_FRAME.map(RxByte::Byte));
        assert_eq!(
            uart.poll_frame_shared(&mut port, &mut buf, 0, 4),
            Some((7, NonZeroU8::new(6)))
        );
        assert!(uart.is_idle());
        assert_eq!(calls.get(), 1);

        uart.begin(&mut port, Counted(&calls), 5);
        assert_eq!(uart.poll_frame_shared(&mut port, &mut buf, 0, 5), None);
        assert_eq!(
            uart.poll_frame_shared(&mut port, &mut buf, 0, 5 + RX_TIMEOUT_MS),
            Some((7, None))
        );
        assert!(uart.is_idle());
        assert_eq!(calls.get(), 2);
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
        let reply_len = reply.len();
        rx[..reply_len].copy_from_slice(&reply);
        uart.start_buffered(&mut port, 1, 253);
        assert_eq!(
            uart.poll_frame_shared(&mut port, &mut rx, reply_len, 254),
            None
        );
        assert_eq!(port.tx_written, reply[..3]);
        port.tx_accept = 32;
        assert_eq!(
            uart.poll_frame_shared(&mut port, &mut rx, reply_len, 0),
            None
        );
        assert_eq!(port.tx_written, reply);
        port.rx_queue
            .extend(REQ_FRAME.into_iter().map(RxByte::Byte));
        assert_eq!(
            uart.poll_frame_shared(&mut port, &mut rx, reply_len, 1),
            Some((1, NonZeroU8::new(6)))
        );
        port.tx_written.clear();
        uart.start(&mut port, &REQ_FRAME, 2, 2);
        assert_eq!(
            uart.poll_frame_shared(&mut port, &mut rx, reply_len, 3),
            None
        );
        assert_eq!(port.tx_written, REQ_FRAME);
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
                rx_buf[..REQ_FRAME.len()].copy_from_slice(&REQ_FRAME);
                tx_session.start_buffered(&mut tx_port, kind, start_ms);
                prop_assert_eq!(
                    tx_session.poll_frame_shared(&mut tx_port, &mut rx_buf, REQ_FRAME.len(), start_ms.wrapping_add(tx_pending_dt)),
                    None
                );
                prop_assert!(!tx_session.is_idle());
                prop_assert!(tx_session.idle_window().is_none());
                prop_assert_eq!(
                    tx_session.poll_frame_shared(&mut tx_port, &mut rx_buf, REQ_FRAME.len(), start_ms.wrapping_add(tx_timeout_dt)),
                    Some((kind, None))
                );
            } else {
                tx_session.start(&mut tx_port, &REQ_FRAME, kind, start_ms);
                prop_assert_eq!(
                    tx_session.poll_frame_shared(&mut tx_port, &mut rx_buf, 0, start_ms.wrapping_add(tx_pending_dt)),
                    None
                );
                prop_assert!(!tx_session.is_idle());
                prop_assert!(tx_session.idle_window().is_none());
                prop_assert_eq!(
                    tx_session.poll_frame_shared(&mut tx_port, &mut rx_buf, 0, start_ms.wrapping_add(tx_timeout_dt)),
                    Some((kind, None))
                );
            }
            prop_assert!(tx_session.is_idle());
            prop_assert!(tx_session.idle_window().is_some());

            // RX timeout path.
            let mut rx_port = MockPort::new(REQ_FRAME.len());
            let mut rx_session = UartSession::new();
            let rx_started = start_ms.wrapping_add(rx_start_dt);
            if buffered {
                rx_buf[..REQ_FRAME.len()].copy_from_slice(&REQ_FRAME);
                rx_session.start_buffered(&mut rx_port, kind, start_ms);
                prop_assert_eq!(
                    rx_session.poll_frame_shared(&mut rx_port, &mut rx_buf, REQ_FRAME.len(), rx_started),
                    None
                );
                prop_assert_eq!(rx_port.tx_written.as_slice(), REQ_FRAME.as_slice());
                prop_assert_eq!(
                    rx_session.poll_frame_shared(&mut rx_port, &mut rx_buf, REQ_FRAME.len(), rx_started.wrapping_add(rx_pending_dt)),
                    None
                );
                prop_assert!(rx_session.idle_window().is_none());
                prop_assert_eq!(
                    rx_session.poll_frame_shared(&mut rx_port, &mut rx_buf, REQ_FRAME.len(), rx_started.wrapping_add(rx_timeout_dt)),
                    Some((kind, None))
                );
            } else {
                rx_session.start(&mut rx_port, &REQ_FRAME, kind, start_ms);
                prop_assert_eq!(
                    rx_session.poll_frame_shared(&mut rx_port, &mut rx_buf, 0, rx_started),
                    None
                );
                prop_assert_eq!(rx_port.tx_written.as_slice(), REQ_FRAME.as_slice());
                prop_assert_eq!(
                    rx_session.poll_frame_shared(&mut rx_port, &mut rx_buf, 0, rx_started.wrapping_add(rx_pending_dt)),
                    None
                );
                prop_assert!(rx_session.idle_window().is_none());
                prop_assert_eq!(
                    rx_session.poll_frame_shared(&mut rx_port, &mut rx_buf, 0, rx_started.wrapping_add(rx_timeout_dt)),
                    Some((kind, None))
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
                let out = session.poll_frame_shared(&mut port, &mut rx_buf, 0, now);
                prop_assert_eq!(out, None);
                prop_assert!(session.idle_window().is_none());
                if port.tx_written.len() == REQ_FRAME.len() {
                    tx_done = true;
                    break;
                }
            }
            if !tx_done {
                port.tx_accept = REQ_FRAME.len();
                prop_assert_eq!(
                    session.poll_frame_shared(&mut port, &mut rx_buf, 0, now),
                    None
                );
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
                match session.poll_frame_shared(&mut port, &mut rx_buf, 0, now) {
                    None => {
                        prop_assert!(session.idle_window().is_none());
                    }
                    other => {
                        completed = other;
                    }
                }
            }

            prop_assert_eq!(
                completed,
                Some((kind, NonZeroU8::new(u8::try_from(reply.len()).unwrap())))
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
                        rx_buf[..REQ_FRAME.len()].copy_from_slice(&REQ_FRAME);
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
                        let outcome = session.poll_frame_shared(&mut port, &mut rx_buf, REQ_FRAME.len(), now);
                        let polls_used = port.rx_polls - polls_before;
                        prop_assert!(polls_used <= usize::from(MAX_DRAIN_POLLS));

                        match outcome {
                            None => {}
                            Some((kind, None)) => {
                                prop_assert_eq!(expected_kind, Some(kind));
                                expected_kind = None;
                            }
                            Some((kind, Some(len))) => {
                                prop_assert_eq!(expected_kind, Some(kind));
                                let len_usize = usize::from(len.get());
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
