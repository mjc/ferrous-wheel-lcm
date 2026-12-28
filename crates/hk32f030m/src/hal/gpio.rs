//! HK32F030M `embedded-hal` 1.0 GPIO pin types and `GPIOx_LCKR` locking.

use super::mmio::{read, write};
use crate::regs::{GPIO_BRR, GPIO_BSRR, GPIO_IDR, GPIO_LCKR, GpioPort};
use core::convert::Infallible;
use embedded_hal::digital::{ErrorType, InputPin, OutputPin};

/// Zero-sized digital input pin (`PORT` = `GPIOx_BASE`, `PIN` in `0..=15`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Input<const PORT: u32, const PIN: u8>;

impl<const PORT: u32, const PIN: u8> Input<PORT, PIN> {
    /// Construct a handle to this input pin.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl<const PORT: u32, const PIN: u8> ErrorType for Input<PORT, PIN> {
    type Error = Infallible;
}

impl<const PORT: u32, const PIN: u8> InputPin for Input<PORT, PIN> {
    #[inline]
    fn is_high(&mut self) -> Result<bool, Self::Error> {
        // SAFETY: `PORT + GPIO_IDR` is a valid read-only GPIO input register.
        Ok(unsafe { read(PORT + GPIO_IDR) } & (1 << PIN) != 0)
    }

    #[inline]
    fn is_low(&mut self) -> Result<bool, Self::Error> {
        // SAFETY: `PORT + GPIO_IDR` is a valid read-only GPIO input register.
        Ok(unsafe { read(PORT + GPIO_IDR) } & (1 << PIN) == 0)
    }
}

/// Zero-sized digital output pin (`PORT` = `GPIOx_BASE`, `PIN` in `0..=15`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Output<const PORT: u32, const PIN: u8>;

impl<const PORT: u32, const PIN: u8> Output<PORT, PIN> {
    /// Construct a handle to this output pin.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl<const PORT: u32, const PIN: u8> ErrorType for Output<PORT, PIN> {
    type Error = Infallible;
}

impl<const PORT: u32, const PIN: u8> OutputPin for Output<PORT, PIN> {
    #[inline]
    fn set_low(&mut self) -> Result<(), Self::Error> {
        // SAFETY: `PORT + GPIO_BRR` atomically resets only `PIN`.
        unsafe { write(PORT + GPIO_BRR, 1 << PIN) };
        Ok(())
    }

    #[inline]
    fn set_high(&mut self) -> Result<(), Self::Error> {
        // SAFETY: `PORT + GPIO_BSRR` atomically sets only `PIN`.
        unsafe { write(PORT + GPIO_BSRR, 1 << PIN) };
        Ok(())
    }
}

/// Lock all 16 pins on `port` via the hardware `GPIOx_LCKR` sequence until reset.
#[inline(never)]
pub fn lock_port(port: GpioPort) {
    let lckr = port.base() + GPIO_LCKR;
    // SAFETY: standard RM/DFP lock sequence (LCKK=1, LCKK=0, LCKK=1, readback).
    unsafe {
        write(lckr, 0x0001_ffff);
        write(lckr, 0x0000_ffff);
        write(lckr, 0x0001_ffff);
        let _ = read(lckr);
    }
}

/// Lock `GPIOA`, `GPIOB`, `GPIOC`, and `GPIOD` pin configurations until reset.
pub fn lock_all_ports() {
    lock_port(GpioPort::A);
    lock_port(GpioPort::B);
    lock_port(GpioPort::C);
    lock_port(GpioPort::D);
}
