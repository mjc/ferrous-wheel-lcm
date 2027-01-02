//! Universal bare-metal HK32F030MF4P6 LCM board support on top of [`hk32f030m`].
//!
//! Pinout from `surfdado/floatwheel 5e64fdc21 LCM/Code/Drive` and `ADV2_LCM_ESC_Core.PDF`
//! on the HK32F030MF4P6 TSSOP-20:
//! - `PA1`: status LED (active-low)
//! - `PA2`: power latch (active-high)
//! - `PA3`: buzzer (active-high)
//! - `PB4`: headlight/taillight PWM (`TIM1_CH2N` `AF3`)
//! - `PB5`: `SWCLK` (strictly preserved)
//! - `PC3`: power button (active-low, internal pull-up)
//! - `PC4`: `ADC1` input (`AF7` analog, footpad 1)
//! - `PC5`: floating input universally (never driven HIGH or LOW; safe on ADV2
//!   where `PC5` ties to `PD2`/`CHG_IN` and preserves HK32 reset Hi-Z on V3.4/PintV)
//! - `PC6` / `PC7`: reverse / forward headlight direction outputs
//! - `PD1` / `PD6`: `USART1` TX / RX (`AF1`, 115200 8N1)
//! - `PD2` / `PD3`: `ADC1` inputs (`AF7` analog, charge sense / footpad 2)
//! - `PD4`: 10-LED WS2812 status bar (GRB order)
//! - `PD5`: `SWDIO` (strictly preserved)
#![forbid(unsafe_code)]

/// Board setup and shutdown shared by both bootloader slots.
pub mod boot;

use crate::signal::{ActiveHigh, ActiveInput, ActiveLow, ActiveOutput};
use crate::uart::{RxByte, UartIdle, UartPort};
use core::convert::Infallible;
use embedded_hal::digital::{ErrorType, OutputPin};
use hk32f030m::hal::{
    adc::{Adc1, AdcChannel, Millivolts, mv_to_counts},
    clock::ResetFlags,
    gpio::{self, Input, Output},
    iwdg::Watchdog,
    system,
    tim1::{DutyPercent, Pwm977Hz},
    time::MillisecondTick,
    usart::{RxPoll, Uart1Ready},
};
use hk32f030m::regs::{GPIOA_BASE, GPIOC_BASE, GPIOD_BASE, Pin};
use lcm_core::{FootpadState, Headlight};
use vesc_leds::hk32f030m::Bitbang;

/// Zero-sized board output pin that refuses `PC5` at compile time.
///
/// The universal bootloader leaves `PC5` as a floating input and locks all
/// GPIO ports before launching the app. Wrapping [`Output`] in `BoardOutput`
/// makes driving `PC5` impossible to compile, complementing the static
/// Thumb-1 binary auditor.
#[derive(Clone, Copy, Debug)]
pub struct BoardOutput<const PORT: u32, const PIN: u8>(Output<PORT, PIN>);

impl<const PORT: u32, const PIN: u8> BoardOutput<PORT, PIN> {
    const fn assert_not_charge_mosfet() {
        assert!(
            !(PORT == GPIOC_BASE && PIN == 5),
            "refusing to create an output handle for PC5 (never drive PC5 high)"
        );
    }

    /// Construct a handle to this board output pin (compile-time checked against `PC5`).
    #[must_use]
    pub const fn new() -> Self {
        const {
            Self::assert_not_charge_mosfet();
        }
        Self(Output::new())
    }

    /// Enable this pin's GPIO clock, synchronize propagation, and latch the
    /// output HIGH before and after configuring output mode (compile-time
    /// checked against `PC5` and protected SWD pins).
    #[inline(always)]
    pub fn enable_and_latch_high() {
        const {
            Self::assert_not_charge_mosfet();
        }
        gpio::enable_and_latch_high::<PORT, PIN>();
    }
}

impl<const PORT: u32, const PIN: u8> Default for BoardOutput<PORT, PIN> {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl<const PORT: u32, const PIN: u8> ErrorType for BoardOutput<PORT, PIN> {
    type Error = Infallible;
}

impl<const PORT: u32, const PIN: u8> OutputPin for BoardOutput<PORT, PIN> {
    #[inline(always)]
    fn set_low(&mut self) -> Result<(), Self::Error> {
        const {
            Self::assert_not_charge_mosfet();
        }
        self.0.set_low()
    }

    #[inline(always)]
    fn set_high(&mut self) -> Result<(), Self::Error> {
        const {
            Self::assert_not_charge_mosfet();
        }
        self.0.set_high()
    }
}

/// Active-low power button input on `PC3`.
pub type PowerButton = ActiveLow<Input<GPIOC_BASE, 3>>;

/// PA2 is low but VDD may persist. Reject bounce on both edges of PC3
/// before requesting a warm reset (the shim reasserts PA2 on that path).
#[inline(always)]
pub fn wait_for_wake(tick: &MillisecondTick) -> ! {
    const STABLE_MS: u32 = 50;
    // Word-sized phases avoid narrowing the expected level on every sample.
    #[derive(Clone, Copy)]
    #[repr(u32)]
    enum WakePhase {
        Released,
        Pressed,
    }
    impl WakePhase {
        fn accepts(self, pressed: bool) -> bool {
            let expected = match self {
                Self::Released => 0,
                Self::Pressed => 1,
            };
            u32::from(pressed) == expected
        }
    }
    let mut want = WakePhase::Released;
    let mut left = STABLE_MS;
    loop {
        Watchdog::pet();
        while !tick.tick() {}
        if want.accepts(PowerButton::default().is_active()) {
            left -= 1;
            if left != 0 {
                continue;
            }
            want = match want {
                WakePhase::Released => WakePhase::Pressed,
                WakePhase::Pressed => system::sys_reset(),
            };
        }
        left = STABLE_MS;
    }
}

const POWER_LATCH_PIN: u8 = 2;

/// Active-low status LED output on `PA1`.
pub type StatusLed = ActiveLow<BoardOutput<GPIOA_BASE, 1>>;
/// Active-high power-latch output on `PA2`.
pub type PowerLatch = ActiveHigh<BoardOutput<GPIOA_BASE, POWER_LATCH_PIN>>;
/// Active-high buzzer output on `PA3`.
pub type Buzzer = ActiveHigh<BoardOutput<GPIOA_BASE, 3>>;
/// Reverse headlight/taillight direction output on `PC6`.
pub type HeadlightRev = ActiveHigh<BoardOutput<GPIOC_BASE, 6>>;
/// Forward headlight/taillight direction output on `PC7`.
pub type HeadlightFwd = ActiveHigh<BoardOutput<GPIOC_BASE, 7>>;

/// Latch `PA2` HIGH immediately on warm resets (`RCC_CSR` high nibble) so the
/// power rail cannot droop during Stage-0 validation.
///
/// Cold boots remain untouched and `RCC_CSR` reset flags are preserved for Stage-1.
#[inline(always)]
pub fn retain_power_on_warm_reset() {
    if ResetFlags::peek().is_warm_reset() {
        BoardOutput::<GPIOA_BASE, POWER_LATCH_PIN>::enable_and_latch_high();
    }
}

const PC6: Pin<GPIOC_BASE, 6> = Pin::new(); // reverse headlight direction
const PC7: Pin<GPIOC_BASE, 7> = Pin::new(); // forward headlight direction

const _: () = {
    use core::mem::size_of;
    assert!(size_of::<PowerButton>() == 0);
    assert!(size_of::<StatusLed>() == 0);
    assert!(size_of::<PowerLatch>() == 0);
    assert!(size_of::<Buzzer>() == 0);
    assert!(size_of::<HeadlightRev>() == 0);
    assert!(size_of::<HeadlightFwd>() == 0);
    assert!(size_of::<AdcReading>() == 2);
};

/// Set headlight/taillight direction (`PC6`/`PC7`) and 976.6 Hz `TIM1_CH2N` brightness (`PB4`).
#[inline(never)]
pub fn set_headlights(pwm: &Pwm977Hz, level: Headlight) {
    gpio::reset_pins::<GPIOC_BASE, { PC6.bit() | PC7.bit() }>();
    let pct = level.signed_percent();
    let duty = if pct > 0 {
        HeadlightFwd::default().activate();
        pct.unsigned_abs()
    } else if pct < 0 {
        HeadlightRev::default().activate();
        pct.unsigned_abs()
    } else {
        0
    };
    pwm.set_percent(DutyPercent::clamped(duty));
}

/// The status bar uses the same guarded `PD4` output in the app and bootloader.
#[must_use]
pub const fn status_bar() -> Bitbang<Output<GPIOD_BASE, 4>> {
    Bitbang(BoardOutput::<GPIOD_BASE, 4>::new().0)
}

/// Bitbang 10 RGB pixels onto the `PD4` WS2812 status bar.
pub fn show_pixels(pixels: &[[u8; 3]; 10]) {
    let Ok(()) = crate::status_bar::write(&mut status_bar(), pixels);
}

/// Default timeout (`ms`) for transmitting one short recovery or poll frame.
pub const TX_TIMEOUT_MS: u32 = 10;

/// Hardware `USART1` adapter implementing [`UartPort`] for the nonblocking session driver.
pub(crate) struct Uart1Port(pub(crate) Uart1Ready);

impl UartPort for Uart1Port {
    fn try_write_byte(&mut self, byte: u8) -> bool {
        self.0.try_write_byte(byte)
    }

    fn poll_rx(&mut self) -> RxByte {
        match self.0.poll_rx() {
            RxPoll::Empty => RxByte::Empty,
            RxPoll::Byte(b) => RxByte::Byte(b),
            RxPoll::Error => RxByte::Error,
        }
    }
}

/// Local analog footpad activation threshold (~2.5 V) in 12-bit ADC counts.
///
/// Also used for ADV2 BMS `PD2` (`CHG_IN`), which reads `>= 2.5 V` unplugged
/// and `< 2.5 V` while charging; boards without that pull-up sit near `0 V`
/// unplugged and never self-latch active-low charge detection.
const FOOTPAD_THRESHOLD_COUNTS: u16 = mv_to_counts(Millivolts::new(2_500));

/// Decoded analog input readings from `ADC1` (`PC4`, `PD3`, `PD2`).
///
/// A `None` field means at least one conversion for that input timed out and
/// must not be treated as a real `0 V` reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AdcReading {
    pub(crate) footpads: Option<FootpadState>,
    pub(crate) pd2_high: Option<bool>,
}

/// Sample all three analog board channels and decode thresholded states.
#[inline(never)]
pub(crate) fn read_adc(adc: &Adc1, _idle: UartIdle<'_, crate::app::PollKind>) -> AdcReading {
    const CHANNELS: [AdcChannel; 3] = [
        AdcChannel::ChargeSense,
        AdcChannel::Footpad2,
        AdcChannel::Footpad1,
    ];
    let mut bits: u8 = 0;
    let mut failed: u8 = 0;
    for ch in CHANNELS {
        bits <<= 1;
        failed <<= 1;
        if let Some(counts) = adc.read_raw(ch) {
            bits |= u8::from(counts >= FOOTPAD_THRESHOLD_COUNTS);
        } else {
            failed |= 1;
        }
    }
    let (footpads, pd2_high) = crate::app::decode_adc_bits(bits, failed);
    AdcReading { footpads, pd2_high }
}
