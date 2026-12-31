//! Polled `USART1` driver (`PD1` TX / `PD6` RX on HK32F030M LCM boards).

use super::mmio::{read, write};
pub use crate::regs::BaudDivider;
use crate::regs::{USART1_BASE, usart1};

/// Result of a single non-blocking poll of `USART1_ISR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxPoll {
    /// No byte ready and no line error.
    Empty,
    /// One byte was read from `USART1_RDR`.
    Byte(u8),
    /// A parity, framing, noise, or overrun error occurred and was cleared.
    Error,
}

/// Zero-sized capability proving `USART1` has been clocked and configured for
/// `8N1` polling.
///
/// Obtained via [`Self::inherited`] in a separately linked bootloader or
/// application after `USART1` is configured.
#[derive(Debug)]
pub struct Uart1Ready {
    _private: (),
}

const _: () = {
    assert!(core::mem::size_of::<Uart1Ready>() == 0);
};

impl Uart1Ready {
    /// Construct a handle for `USART1` already initialized by the bootloader.
    ///
    /// # Safety
    ///
    /// Caller must guarantee `USART1EN` is enabled and `USART1` is configured
    /// for `8N1` TX+RX at the expected baud rate.
    #[must_use]
    pub const unsafe fn inherited() -> Self {
        Self { _private: () }
    }

    /// Return `true` if `USART1_ISR.TXE` (bit 7) is set (transmit buffer empty).
    #[inline]
    #[must_use]
    #[allow(clippy::unused_self)] // typestate token proves USART1 init
    pub fn is_tx_empty(&self) -> bool {
        // SAFETY: reading read-only status register `USART1_ISR`.
        unsafe { read(USART1_BASE + usart1::ISR) & usart1::ISR_TXE != 0 }
    }

    /// Non-blocking single-byte transmit attempt.
    ///
    /// Returns `true` if `TXE` was set and `byte` was written to `USART1_TDR`.
    #[inline]
    #[must_use]
    #[allow(clippy::unused_self)] // typestate token proves USART1 init
    pub fn try_write_byte(&self, byte: u8) -> bool {
        if !self.is_tx_empty() {
            return false;
        }
        // SAFETY: `TXE` is set, so `USART1_TDR` accepts a byte.
        unsafe { write(USART1_BASE + usart1::TDR, u32::from(byte)) };
        true
    }

    /// Poll `USART1_ISR` once without blocking.
    #[inline]
    #[must_use]
    #[allow(clippy::unused_self)] // typestate token proves USART1 init
    pub fn poll_rx(&self) -> RxPoll {
        // SAFETY: polling `USART1_ISR`, clearing line errors via `ICR`, reading `RDR`.
        unsafe {
            let status = read(USART1_BASE + usart1::ISR);
            if status & usart1::ISR_ERRORS != 0 {
                write(USART1_BASE + usart1::ICR, usart1::ISR_ERRORS);
                let _ = read(USART1_BASE + usart1::RDR);
                return RxPoll::Error;
            }
            if status & usart1::ISR_RXNE == 0 {
                return RxPoll::Empty;
            }
            RxPoll::Byte(read(USART1_BASE + usart1::RDR).to_le_bytes()[0])
        }
    }

    /// Drain pending RX bytes and clear sticky line errors up to `max_polls` iterations.
    #[expect(
        clippy::inline_always,
        reason = "single-use bootloader helper avoids call overhead and keeps flash within budget"
    )]
    #[allow(clippy::unused_self)] // typestate token proves USART1 init
    #[inline(always)]
    pub fn drain_rx(&self, mut max_polls: u32) {
        if max_polls == 0 {
            return;
        }
        // SAFETY: `self` proves `USART1` is clocked and enabled; `ICR` is write-1-to-clear.
        unsafe {
            loop {
                if read(USART1_BASE + usart1::ISR) & (usart1::ISR_ERRORS | usart1::ISR_RXNE) == 0 {
                    break;
                }
                write(USART1_BASE + usart1::ICR, usart1::ISR_ERRORS);
                let _ = read(USART1_BASE + usart1::RDR);
                max_polls -= 1;
                if max_polls == 0 {
                    break;
                }
            }
        }
    }
}
