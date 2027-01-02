//! `TIM1_CH2N` (`PB4 AF3`, complementary output) inverted PWM driver.
//!
//! - [`Pwm977Hz`] (`PSC = 31`, `ARR = 1023`): `32 MHz / 32 / 1024 = 976.5625 Hz`
//!   (ALCM headlight/status frequency).
//!   - Inverted polarity matching `TIM1_CH2N` on `PB4`: `CCR2 = 1024` for `0%`,
//!     `CCR2 = 0` for `100%`.
//!   - [`Pwm977Hz::set_percent`] avoids division.
//!
//! Both `CC2E | CC2P` and `CC2NE | CC2NP` are currently enabled for parity
//! with the original Floatwheel firmware; `PB4 AF3` drives `TIM1_CH2N`.

use super::mmio::write;
use crate::regs::{TIM1_BASE, tim1};

/// Prescaler (`31`) dividing 32 MHz `PCLK` to 1 MHz for 976.5625 Hz PWM.
pub const TIM1_PSC_977HZ: u32 = 31;

/// Auto-reload value (`1023`) for a 976.5625 Hz PWM period (`1024` ticks at 1 MHz).
pub const TIM1_PERIOD_977HZ: u32 = 1023;

/// Full cycle tick count (`1024`) for [`Pwm977Hz`] (`CCR2 = 1024` is true `0%`).
pub const TIM1_FULL_PERIOD_977HZ: u32 = TIM1_PERIOD_977HZ + 1;

#[inline]
const fn widen_u8_to_u32(value: u8) -> u32 {
    u32::from_le_bytes([value, 0, 0, 0])
}

/// Zero-sized capability proving `TIM1_CH2N` (`PB4 AF3`) is clocked and
/// configured for 976.5625 Hz inverted PWM (`32 MHz / 32 / 1024`, ALCM).
///
/// The app calls
/// [`BootPeripherals::start_pwm_977hz_and_adc1`](super::clock::BootPeripherals::start_pwm_977hz_and_adc1).
#[derive(Debug)]
pub struct Pwm977Hz {
    _private: (),
}

const _: () = {
    assert!(core::mem::size_of::<Pwm977Hz>() == 0);
};

impl Pwm977Hz {
    /// Configure `TIM1_CH2N` (`PB4 AF3`) for 976.5625 Hz inverted PWM at
    /// 32 MHz `PCLK` with output fully inactive (`CCR2 = 1024`).
    ///
    /// Caller enables `TIM1EN` and proves the 32 MHz `PCLK` contract first.
    pub(crate) fn init() -> Self {
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "atomic TIM1 inverted-PWM initialization sequence"
        )]
        // SAFETY: caller establishes the clock contract and `TIM1EN` gate.
        unsafe {
            write(TIM1_BASE + tim1::PSC, TIM1_PSC_977HZ);
            write(TIM1_BASE + tim1::ARR, TIM1_PERIOD_977HZ);
            write(TIM1_BASE + tim1::CCR2, TIM1_FULL_PERIOD_977HZ);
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

/// Validated PWM duty percentage (`0..=100`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DutyPercent(u8);

impl DutyPercent {
    /// Clamp an external percentage at its input boundary.
    #[must_use]
    pub const fn clamped(value: u8) -> Self {
        Self(if value <= 100 { value } else { 100 })
    }

    /// Raw validated percentage.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Pwm977Hz {
    /// Write `TIM1_CCR2` for a validated percentage using division-free
    /// inverted scaling (`0` -> `1024` off, `100` -> `0` full on).
    ///
    /// Uses `(pct * 2622) >> 8`, which hits exact quartile points
    /// (`0`, `256`, `512`, `768`, `1024`).
    #[inline]
    pub fn set_percent(&self, duty_pct: DutyPercent) {
        let pct = duty_pct.get();
        let active = (widen_u8_to_u32(pct) * 2_622) >> 8;
        // SAFETY: `TIM1_CCR2` is a valid compare register permitted in apps.
        unsafe {
            write(TIM1_BASE + tim1::CCR2, TIM1_FULL_PERIOD_977HZ - active);
        }
    }
}
