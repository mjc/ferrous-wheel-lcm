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
use core::convert::Infallible;
use embedded_hal::digital::{ErrorType, OutputPin};
use hk32f030m::hal::{
    gpio::{self, Input, Output},
    tim1::Pwm100Hz,
    time::MillisecondTick,
    usart::{RxPoll, Uart1Ready},
    ws2812,
};
use hk32f030m::regs::{GPIOA_BASE, GPIOC_BASE, GPIOD_BASE, Pin};
use lcm_core::Headlight;
use vesc_protocol::push_short_frame_byte;

#[cfg(all(feature = "pintv", feature = "adv2"))]
compile_error!("select one board: use --no-default-features --features pintv to override ADV2");

#[cfg(any(
    feature = "xrv",
    feature = "gtv",
    feature = "adv-p42a",
    feature = "adv-dg40"
))]
compile_error!("the LCM binaries currently support pintv and adv2 board features");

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
#[cfg(feature = "adv2")]
pub type SelectedBoard = lcm_core::Adv2;
/// Compile-time board profile ZST for the linked app slot.
#[cfg(not(feature = "adv2"))]
pub type SelectedBoard = lcm_core::PintV;

const _: () = {
    use core::mem::size_of;
    assert!(size_of::<PowerButton>() == 0);
    assert!(size_of::<StatusLed>() == 0);
    assert!(size_of::<PowerLatch>() == 0);
    assert!(size_of::<Buzzer>() == 0);
    assert!(size_of::<HeadlightRev>() == 0);
    assert!(size_of::<HeadlightFwd>() == 0);
    assert!(size_of::<SelectedBoard>() == 0);
};

/// Set headlight/taillight direction (`PC6`/`PC7`) and `TIM1_CH2N` brightness (`PB4`).
pub fn set_headlights(pwm: &Pwm100Hz, level: Headlight) {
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
        u16::from(pct.unsigned_abs())
    } else if pct < 0 {
        enable_reverse();
        u16::from(pct.unsigned_abs())
    } else {
        0
    };
    pwm.set_legacy_floatwheel_percent(duty);
}

/// Bitbang 10 RGB pixels onto the `PD4` WS2812 status bar.
pub fn show_pixels(pixels: &[[u8; 3]; 10]) {
    ws2812::bitbang_10_grb::<GPIOD_BASE, 4>(pixels);
}

/// Default timeout (`ms`) for transmitting one short recovery or poll frame.
pub const TX_TIMEOUT_MS: u32 = 10;
/// Maximum consecutive reads performed by [`drain_rx`] so a permanently faulted
/// RX line cannot spin forever without returning to the watchdog loop.
const MAX_DRAIN_POLLS: u8 = 64;

/// Drain stale RX bytes and clear pending `USART1_ISR` line errors before TX.
#[inline(never)]
pub fn drain_rx(uart: &Uart1Ready) {
    let mut remaining = MAX_DRAIN_POLLS;
    while remaining != 0 {
        match uart.poll_rx() {
            RxPoll::Empty => return,
            RxPoll::Byte(_) | RxPoll::Error => remaining -= 1,
        }
    }
}

/// One timebase for UART deadlines and the remaining display period.
/// COUNTFLAG only records one wrap while unpolled. Long blocking work (e.g.
/// EEPROM programming) can lengthen a frame, never create catch-up frames.
pub(crate) struct FrameClock {
    pub(crate) tick: MillisecondTick,
    elapsed: u32,
}

impl FrameClock {
    pub(crate) fn new(tick: MillisecondTick) -> Self {
        Self { tick, elapsed: 0 }
    }

    fn tick(&mut self) {
        let wrapped = self.tick.tick();
        self.elapsed += u32::from(wrapped);
    }

    pub(crate) fn finish(&mut self) {
        // Keep the phase of the inherited millisecond timer across frames.
        self.tick
            .wait_ms_ticks(crate::power::IDLE_TICK_MS.saturating_sub(self.elapsed));
        self.elapsed = 0;
    }
}

/// Transmit `bytes` over `USART1` using a bounded `SysTick` timeout.
///
/// Returns `false` if `TXE` stalls past `timeout_ms` ticks.
#[inline(never)]
pub(crate) fn write_bytes_timeout(
    uart: &Uart1Ready,
    clock: &mut FrameClock,
    bytes: &[u8],
    timeout_ms: u32,
) -> bool {
    let deadline = clock.elapsed + timeout_ms;
    for &b in bytes {
        while !uart.try_write_byte(b) {
            if clock.elapsed == deadline {
                return false;
            }
            clock.tick();
        }
    }
    true
}

/// Receive one short VESC frame (`0x02 <len> <payload> <crc16_be> 0x03`) from
/// `USART1` within `timeout_ms` 1 ms SysTick ticks.
#[inline(always)]
pub(crate) fn receive_short_frame(
    uart: &Uart1Ready,
    clock: &mut FrameClock,
    buf: &mut [u8],
    timeout_ms: u32,
) -> Option<usize> {
    if buf.len() < vesc_protocol::SHORT_FRAME_OVERHEAD {
        return None;
    }
    let mut used = 0;
    let deadline = clock.elapsed + timeout_ms;
    while clock.elapsed != deadline {
        clock.tick();
        let byte = match uart.poll_rx() {
            RxPoll::Empty => continue,
            RxPoll::Error => {
                used = 0;
                continue;
            }
            RxPoll::Byte(b) => b,
        };
        match push_short_frame_byte(buf, &mut used, byte, false) {
            Ok(Some(len)) => return Some(len),
            Ok(None) => {}
            Err(_) => used = 0,
        }
    }
    None
}
