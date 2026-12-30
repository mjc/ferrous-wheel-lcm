//! `TIM1_CH2N` (`PB4 AF3`, complementary output) inverted PWM driver
//! implementing `embedded-hal::pwm::SetDutyCycle`.
//!
//! Supported periods at 32 MHz `PCLK`:
//! - [`Pwm100Hz`] (`PSC = 31`, `ARR = 9999`): `32 MHz / 32 / 10_000 = 100 Hz`.
//!   - [`SetDutyCycle`] and [`Pwm100Hz::set_percent`] use true full-range PWM
//!     mode 2 endpoints (`CCR2 = 10_000` for fully inactive `0%`, `CCR2 = 0`
//!     for fully active `100%`).
//!   - [`Pwm100Hz::set_legacy_floatwheel_percent`] preserves the legacy
//!     Floatwheel curve (`9999` / `99`) for board code migrating from C.
//! - [`Pwm977Hz`] (`PSC = 31`, `ARR = 1023`): `32 MHz / 32 / 1024 = 976.5625 Hz`
//!   (ALCM headlight/status frequency).
//!   - Inverted polarity matching `TIM1_CH2N` on `PB4`: `CCR2 = 1024` for `0%`,
//!     `CCR2 = 0` for `100%`.
//!   - [`Pwm977Hz::set_percent`] and [`Pwm977Hz::set_u8_level`] avoid division.
//!
//! Both `CC2E | CC2P` and `CC2NE | CC2NP` are currently enabled for parity
//! with the original Floatwheel firmware; `PB4 AF3` drives `TIM1_CH2N`.

use super::mmio::write;
use crate::regs::{TIM1_BASE, tim1};
use core::convert::Infallible;
use embedded_hal::pwm::{ErrorType, SetDutyCycle};

/// Auto-reload value (`9999`) for a 100 Hz PWM period (`10_000` ticks at 1 MHz).
pub const TIM1_PERIOD: u32 = tim1::PERIOD_100HZ;

/// Prescaler (`31`) dividing 32 MHz `PCLK` to 1 MHz for 976.5625 Hz PWM.
pub const TIM1_PSC_977HZ: u16 = 31;

/// Auto-reload value (`1023`) for a 976.5625 Hz PWM period (`1024` ticks at 1 MHz).
pub const TIM1_PERIOD_977HZ: u16 = 1023;

/// Full cycle tick count (`1024`) for [`Pwm977Hz`] (`CCR2 = 1024` is true `0%`).
pub const TIM1_FULL_PERIOD_977HZ: u32 = 1024;

#[inline]
const fn widen_u8_to_u32(value: u8) -> u32 {
    u32::from_le_bytes([value, 0, 0, 0])
}

#[inline]
const fn widen_u16_to_u32(value: u16) -> u32 {
    let [b0, b1] = value.to_le_bytes();
    u32::from_le_bytes([b0, b1, 0, 0])
}

/// Zero-sized capability proving `TIM1_CH2N` (`PB4 AF3`) is clocked and
/// configured for inverted PWM with prescaler `PSC` and auto-reload `ARR`.
#[derive(Debug)]
pub struct Pwm<const PSC: u16, const ARR: u16> {
    _private: (),
}

/// 100 Hz inverted PWM driver (`32 MHz / 32 / 10_000`).
///
/// The app calls [`BootPeripherals::start_pwm`](super::clock::BootPeripherals::start_pwm).
pub type Pwm100Hz = Pwm<31, 9999>;

/// 976.5625 Hz inverted PWM driver (`32 MHz / 32 / 1024`, ALCM).
///
/// The app calls
/// [`BootPeripherals::start_pwm_977hz`](super::clock::BootPeripherals::start_pwm_977hz).
pub type Pwm977Hz = Pwm<TIM1_PSC_977HZ, TIM1_PERIOD_977HZ>;

const _: () = {
    assert!(core::mem::size_of::<Pwm100Hz>() == 0);
    assert!(core::mem::size_of::<Pwm977Hz>() == 0);
};

impl<const PSC: u16, const ARR: u16> Pwm<PSC, ARR> {
    /// Configure `TIM1_CH2N` (`PB4 AF3`) for inverted PWM at 32 MHz `PCLK`
    /// with output fully inactive (`CCR2 = ARR + 1`).
    ///
    /// Caller enables `TIM1EN` and proves the 32 MHz `PCLK` contract first.
    pub(crate) fn init() -> Self {
        let psc = widen_u16_to_u32(PSC);
        let arr = widen_u16_to_u32(ARR);
        let off_ccr2 = arr + 1;
        // SAFETY: caller establishes the clock contract and `TIM1EN` gate.
        unsafe {
            write(TIM1_BASE + tim1::PSC, psc);
            write(TIM1_BASE + tim1::ARR, arr);
            write(TIM1_BASE + tim1::CCR2, off_ccr2);
            write(
                TIM1_BASE + tim1::CCMR1,
                tim1::CCMR1_OC2PE | tim1::CCMR1_OC2M_PWM2,
            );
            write(TIM1_BASE + tim1::CR2, tim1::CR2_OIS2_SET);
            write(TIM1_BASE + tim1::CCER, tim1::CCER_CH2_ACTIVE_LOW);
            write(TIM1_BASE + tim1::BDTR, tim1::BDTR_MOE);
            write(TIM1_BASE + tim1::CR1, tim1::CR1_ARPE);
            write(TIM1_BASE + tim1::EGR, tim1::EGR_UG);
            write(TIM1_BASE + tim1::CR1, tim1::CR1_ARPE | tim1::CR1_CEN);
        }
        Self { _private: () }
    }
}

impl Pwm100Hz {
    /// Configure `TIM1_CH2N` (`PB4 AF3`) for 100 Hz inverted PWM at 32 MHz
    /// `PCLK` with output fully inactive (`CCR2 = 10_000`).
    ///
    /// Caller enables `TIM1EN` and proves the 32 MHz `PCLK` contract first.
    pub(crate) fn init_100hz() -> Self {
        Self::init()
    }

    /// Write `TIM1_CCR2` using true full-range PWM-mode-2 endpoints
    /// (`0` -> `10_000` fully inactive, `100` -> `0` fully active, clamped).
    #[inline]
    #[allow(clippy::unused_self)] // typestate token proves TIM1_CH2N init
    pub fn set_percent(&self, duty_pct: u16) {
        // SAFETY: `TIM1_CCR2` is a valid compare register permitted in apps.
        unsafe {
            write(
                TIM1_BASE + tim1::CCR2,
                tim1::duty_to_ccr2_full_range(duty_pct),
            );
        }
    }

    /// Write `TIM1_CCR2` using the legacy Floatwheel headlight curve
    /// (`0` -> `9999`, `100` -> `99`, clamped).
    ///
    /// Leaves switching intervals at both endpoints; board-specific brightness
    /// curves belong in `lcm-fw`.
    #[inline]
    #[allow(clippy::unused_self)] // typestate token proves TIM1_CH2N init
    pub fn set_legacy_floatwheel_percent(&self, duty_pct: u16) {
        // SAFETY: `TIM1_CCR2` is a valid compare register permitted in apps.
        unsafe {
            write(TIM1_BASE + tim1::CCR2, tim1::duty_to_ccr2(duty_pct));
        }
    }
}

impl Pwm977Hz {
    /// Configure `TIM1_CH2N` (`PB4 AF3`) for 976.5625 Hz inverted PWM at
    /// 32 MHz `PCLK` with output fully inactive (`CCR2 = 1024`).
    ///
    /// Caller enables `TIM1EN` and proves the 32 MHz `PCLK` contract first.
    pub(crate) fn init_977hz() -> Self {
        Self::init()
    }

    /// Write `TIM1_CCR2` for a `0..=100` percentage using division-free
    /// inverted scaling (`0` -> `1024` off, `100` -> `0` full on, clamped).
    ///
    /// Uses `(pct * 2622) >> 8`, which hits exact quartile points
    /// (`0`, `256`, `512`, `768`, `1024`).
    #[inline]
    #[allow(clippy::unused_self)] // typestate token proves TIM1_CH2N init
    pub fn set_percent(&self, duty_pct: u8) {
        let pct = duty_pct.min(100);
        let active = (widen_u8_to_u32(pct) * 2_622) >> 8;
        // SAFETY: `TIM1_CCR2` is a valid compare register permitted in apps.
        unsafe {
            write(TIM1_BASE + tim1::CCR2, TIM1_FULL_PERIOD_977HZ - active);
        }
    }

    /// Write `TIM1_CCR2` for an 8-bit brightness level (`0..=255` ->
    /// `1024..=0`) using division-free scaling:
    /// `1024 - (level << 2) - (level >> 6)` for `0..=254`, and `0` at `255`
    /// for true `100%` active output.
    #[inline]
    #[allow(clippy::unused_self)] // typestate token proves TIM1_CH2N init
    pub fn set_u8_level(&self, level: u8) {
        let ccr2 = if level == u8::MAX {
            0
        } else {
            let v = widen_u8_to_u32(level);
            TIM1_FULL_PERIOD_977HZ - (v << 2) - (v >> 6)
        };
        // SAFETY: `TIM1_CCR2` is a valid compare register permitted in apps.
        unsafe {
            write(TIM1_BASE + tim1::CCR2, ccr2);
        }
    }
}

impl ErrorType for Pwm100Hz {
    type Error = Infallible;
}

impl SetDutyCycle for Pwm100Hz {
    #[inline]
    fn max_duty_cycle(&self) -> u16 {
        100
    }

    #[inline]
    fn set_duty_cycle(&mut self, duty: u16) -> Result<(), Self::Error> {
        self.set_percent(duty);
        Ok(())
    }
}

impl ErrorType for Pwm977Hz {
    type Error = Infallible;
}

impl SetDutyCycle for Pwm977Hz {
    #[inline]
    fn max_duty_cycle(&self) -> u16 {
        1_024
    }

    #[inline]
    fn set_duty_cycle(&mut self, duty: u16) -> Result<(), Self::Error> {
        let clamped = duty.min(1_024);
        // SAFETY: `TIM1_CCR2` is a valid compare register permitted in apps.
        unsafe {
            write(
                TIM1_BASE + tim1::CCR2,
                TIM1_FULL_PERIOD_977HZ - widen_u16_to_u32(clamped),
            );
        }
        Ok(())
    }
}
