//! Bare-metal PintV / ADV2 LCM board support on top of [`hk32f030m`].
//!
//! Pinout from `surfdado/floatwheel 5e64fdc21 LCM/Code/Drive` on the
//! HK32F030MF4P6 TSSOP-20:
//! - `PA1`: status LED (active-low)
//! - `PA2`: power latch (active-high)
//! - `PA3`: buzzer (active-high)
//! - `PB4`: headlight/taillight PWM (`TIM1_CH2N` `AF3`)
//! - `PB5`: `SWCLK` (strictly preserved)
//! - `PC3`: power button (active-low, internal pull-up)
//! - `PC4`: `ADC1` input (`AF7` analog)
//! - `PC5`: charge control / `CHG_IN` (never driven HIGH; floating input on ADV2
//!   per `ADV2_LCM_ESC_Core.PDF`, output LOW on non-ADV2; hardware continuity unverified)
//! - `PC6` / `PC7`: reverse / forward headlight direction outputs
//! - `PD1` / `PD6`: `USART1` TX / RX (`AF1`, 115200 8N1)
//! - `PD2` / `PD3`: `ADC1` inputs (`AF7` analog)
//! - `PD4`: 10-LED WS2812 status bar (GRB order)
//! - `PD5`: `SWDIO` (strictly preserved)

use crate::signal::{ActiveHigh, ActiveLow, ActiveOutput};
use crate::uart::{RxByte, UartPort};
use core::convert::Infallible;
use embedded_hal::digital::{ErrorType, OutputPin};
use hk32f030m::hal::{
    adc::{Adc1, AdcChannel, mv_to_counts},
    gpio::{self, Input, Output},
    tim1::Pwm977Hz,
    usart::{RxPoll, Uart1Ready},
    ws2812,
};
use hk32f030m::regs::{GPIOA_BASE, GPIOC_BASE, GPIOD_BASE, Pin};
use lcm_core::{FootpadState, Headlight};

const fn flag(on: bool) -> usize {
    if on { 1 } else { 0 }
}

const BOARD_FEATURE_COUNT: usize = flag(cfg!(feature = "pintv"))
    + flag(cfg!(feature = "xrv"))
    + flag(cfg!(feature = "gtv"))
    + flag(cfg!(feature = "adv-p42a"))
    + flag(cfg!(feature = "adv-dg40"))
    + flag(cfg!(feature = "adv2"))
    + flag(cfg!(feature = "atom"));

const _: () = assert!(
    BOARD_FEATURE_COUNT == 1,
    "select exactly one LCM board feature (use --no-default-features --features <board>)"
);

/// Zero-sized board output pin that refuses `PC5` on every profile at compile time.
///
/// The LCM firmware never drives `PC5` high. On non-ADV2 boards the bootloader
/// holds `PC5` LOW; on ADV2 the published schematic ties `PC5` to `PD2`/`CHG_IN`
/// so the bootloader leaves it a floating input. Wrapping [`Output`] in
/// `BoardOutput` makes driving `PC5` high impossible to compile, complementing
/// the static Thumb-1 binary auditor.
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
/// Active-low status LED output on `PA1`.
pub type StatusLed = ActiveLow<BoardOutput<GPIOA_BASE, 1>>;
/// Active-high power-latch output on `PA2`.
pub type PowerLatch = ActiveHigh<BoardOutput<GPIOA_BASE, 2>>;
/// Active-high buzzer output on `PA3`.
pub type Buzzer = ActiveHigh<BoardOutput<GPIOA_BASE, 3>>;
/// Reverse headlight/taillight direction output on `PC6`.
pub type HeadlightRev = ActiveHigh<BoardOutput<GPIOC_BASE, 6>>;
/// Forward headlight/taillight direction output on `PC7`.
pub type HeadlightFwd = ActiveHigh<BoardOutput<GPIOC_BASE, 7>>;

const PC6: Pin<GPIOC_BASE, 6> = Pin::new(); // reverse headlight direction
const PC7: Pin<GPIOC_BASE, 7> = Pin::new(); // forward headlight direction

/// Compile-time board profile ZST for the linked app slot.
#[cfg(feature = "pintv")]
pub type SelectedBoard = lcm_core::PintV;
/// Compile-time board profile ZST for the linked app slot.
#[cfg(feature = "xrv")]
pub type SelectedBoard = lcm_core::Xrv;
/// Compile-time board profile ZST for the linked app slot.
#[cfg(feature = "gtv")]
pub type SelectedBoard = lcm_core::Gtv;
/// Compile-time board profile ZST for the linked app slot.
#[cfg(feature = "adv-p42a")]
pub type SelectedBoard = lcm_core::AdvP42a;
/// Compile-time board profile ZST for the linked app slot.
#[cfg(feature = "adv-dg40")]
pub type SelectedBoard = lcm_core::AdvDg40;
/// Compile-time board profile ZST for the linked app slot.
#[cfg(feature = "adv2")]
pub type SelectedBoard = lcm_core::Adv2;
/// Compile-time board profile ZST for the linked app slot.
#[cfg(feature = "atom")]
pub type SelectedBoard = lcm_core::Atom;

const _: () = {
    use core::mem::size_of;
    assert!(size_of::<PowerButton>() == 0);
    assert!(size_of::<StatusLed>() == 0);
    assert!(size_of::<PowerLatch>() == 0);
    assert!(size_of::<Buzzer>() == 0);
    assert!(size_of::<HeadlightRev>() == 0);
    assert!(size_of::<HeadlightFwd>() == 0);
    assert!(size_of::<SelectedBoard>() == 0);
    assert!(size_of::<AdcReading>() == 2);
};

/// Set headlight/taillight direction (`PC6`/`PC7`) and 976.6 Hz `TIM1_CH2N` brightness (`PB4`).
pub fn set_headlights(pwm: &Pwm977Hz, level: Headlight) {
    // Keep each `GPIOC_BSRR` write in a separate non-inlined function so the
    // static Thumb-1 auditor always sees constant masks without bit 5 (`PC5`).
    #[inline(never)]
    fn enable_forward() {
        HeadlightFwd::default().activate();
    }
    #[inline(never)]
    fn enable_reverse() {
        HeadlightRev::default().activate();
    }

    gpio::reset_pins::<GPIOC_BASE, { PC6.bit() | PC7.bit() }>();
    let pct = level.signed_percent();
    let duty = if pct > 0 {
        enable_forward();
        pct.unsigned_abs()
    } else if pct < 0 {
        enable_reverse();
        pct.unsigned_abs()
    } else {
        0
    };
    pwm.set_percent(duty);
}

/// Bitbang 10 RGB pixels onto the `PD4` WS2812 status bar.
pub fn show_pixels(pixels: &[[u8; 3]; 10]) {
    ws2812::bitbang_10_grb::<GPIOD_BASE, 4>(pixels);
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
const FOOTPAD_THRESHOLD_COUNTS: u16 = mv_to_counts(2_500);
/// ADV2 BMS `PD2` (`SENS_Charge`) active-low charger-present threshold (< 3.0 V)
/// in 12-bit ADC counts.
#[cfg(feature = "adv2")]
const ADV2_CHARGE_SENSE_COUNTS: u16 = mv_to_counts(3_000);

/// Decoded analog input readings from `ADC1` (`PC4`, `PD3`, `PD2`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AdcReading {
    pub(crate) footpads: FootpadState,
    pub(crate) charger_present: bool,
}

/// Sample the analog board channels and decode thresholded states
/// (`PD2` charge sense is only sampled on ADV2).
pub(crate) fn read_adc(adc: &Adc1) -> AdcReading {
    #[inline(never)]
    fn read_above(adc: &Adc1, ch: AdcChannel, threshold: u16) -> bool {
        adc.read_raw(ch).is_some_and(|counts| counts >= threshold)
    }
    let left = read_above(adc, AdcChannel::Footpad1, FOOTPAD_THRESHOLD_COUNTS);
    let right = read_above(adc, AdcChannel::Footpad2, FOOTPAD_THRESHOLD_COUNTS);
    let footpads = match (left, right) {
        (false, false) => FootpadState::None,
        (true, false) => FootpadState::Left,
        (false, true) => FootpadState::Right,
        (true, true) => FootpadState::Both,
    };
    #[cfg(feature = "adv2")]
    let charger_present = adc
        .read_raw(AdcChannel::ChargeSense)
        .is_some_and(|counts| counts < ADV2_CHARGE_SENSE_COUNTS);
    #[cfg(not(feature = "adv2"))]
    let charger_present = false;
    AdcReading {
        footpads,
        charger_present,
    }
}
