//! HK32F030M `embedded-hal` 1.0 GPIO pin types (`Input`, `Output`) and the
//! bulk set and reset helpers, which guard against protected SWD pins.

use super::mmio::{read, write};
use crate::regs::{
    GPIO_BRR, GPIO_BSRR, GPIO_IDR, GPIO_MODER, Pin, PinMode, RCC_BASE, is_valid_gpio_port, rcc,
};
use core::convert::Infallible;
use embedded_hal::digital::{ErrorType, InputPin, OutputPin};

/// Zero-sized digital input pin (`PORT` = `GPIOx_BASE`, register bit `PIN` in `0..=15`).
///
/// Validation checks the 16-bit register slot (`0..=15`) matching the host
/// auditor's full-port model; it does **not** verify that `PIN` is physically
/// bonded on the HK32F030MF4P6 TSSOP-20 package (for instance, `PC12` does not
/// exist on TSSOP-20). Callers remain responsible for checking package pinout.
#[derive(Clone, Copy, Debug)]
pub struct Input<const PORT: u32, const PIN: u8> {
    _private: (),
}

impl<const PORT: u32, const PIN: u8> Input<PORT, PIN> {
    const fn assert_valid() {
        assert!(is_valid_gpio_port(PORT), "invalid HK32F030M GPIO port base");
        assert!(PIN < 16, "GPIO pin index must be in 0..=15");
    }

    /// Construct a handle to this input pin (compile-time validated port & register bit `0..=15`;
    /// does not check physical package bonding on TSSOP-20).
    #[must_use]
    pub const fn new() -> Self {
        const {
            Self::assert_valid();
        }
        Self { _private: () }
    }
}

impl<const PORT: u32, const PIN: u8> Default for Input<PORT, PIN> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<const PORT: u32, const PIN: u8> ErrorType for Input<PORT, PIN> {
    type Error = Infallible;
}

impl<const PORT: u32, const PIN: u8> InputPin for Input<PORT, PIN> {
    #[inline]
    fn is_high(&mut self) -> Result<bool, Self::Error> {
        const {
            Self::assert_valid();
        }
        // SAFETY: `PORT + GPIO_IDR` is a compile-time validated read-only GPIO register.
        Ok(unsafe { super::mmio::read(PORT + GPIO_IDR) } & (1 << PIN) != 0)
    }

    #[inline]
    fn is_low(&mut self) -> Result<bool, Self::Error> {
        self.is_high().map(|high| !high)
    }
}

/// Zero-sized digital output pin (`PORT` = `GPIOx_BASE`, register bit `PIN` in `0..=15`),
/// compile-time guarded against protected SWD pins (`PB5`, `PD5`, `PA13`/`PA14`).
///
/// Like [`Input`], validation covers the 16-bit register slot and does
/// **not** check physical TSSOP-20 package bonding; verify the board schematic
/// before instantiating higher pin indices.
#[derive(Clone, Copy, Debug)]
pub struct Output<const PORT: u32, const PIN: u8> {
    _private: (),
}

impl<const PORT: u32, const PIN: u8> Output<PORT, PIN> {
    const BIT: u32 = Pin::<PORT, PIN>::new().bit();

    /// Construct a handle to this output pin (compile-time checked against SWD pins
    /// within register indices `0..=15`; does not check physical package bonding).
    #[must_use]
    pub const fn new() -> Self {
        let _ = Self::BIT;
        Self { _private: () }
    }
}

impl<const PORT: u32, const PIN: u8> Default for Output<PORT, PIN> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: `Output` validates the GPIO port and excludes SWD pins at compile time.
// `BIT` selects one pin in the low half, and HK32 `GPIOx_BRR` is `GPIOx_BSRR + 16`.
unsafe impl<const PORT: u32, const PIN: u8> vesc_leds::hk32f030m::DataPin for Output<PORT, PIN> {
    const BSRR: u32 = {
        assert!(GPIO_BRR - GPIO_BSRR == 16);
        PORT + GPIO_BSRR
    };
    const MASK: u32 = Self::BIT;
}

impl<const PORT: u32, const PIN: u8> ErrorType for Output<PORT, PIN> {
    type Error = Infallible;
}

impl<const PORT: u32, const PIN: u8> OutputPin for Output<PORT, PIN> {
    #[inline]
    fn set_low(&mut self) -> Result<(), Self::Error> {
        // SAFETY: `PORT + GPIO_BRR` atomically resets only non-SWD `PIN`.
        unsafe { write(PORT + GPIO_BRR, Self::BIT) };
        Ok(())
    }

    #[inline]
    fn set_high(&mut self) -> Result<(), Self::Error> {
        // SAFETY: `PORT + GPIO_BSRR` atomically sets only non-SWD `PIN`.
        unsafe { write(PORT + GPIO_BSRR, Self::BIT) };
        Ok(())
    }
}

/// Enable the AHB clock for `PORT`, synchronize clock-gate propagation, and
/// configure non-SWD `PIN` as a push-pull output driven HIGH before and after
/// switching `GPIOx_MODER`.
///
/// The pre-`MODER` `BSRR` write prevents a LOW glitch when transitioning out of
/// HK32F030M's analog reset state, and the post-`MODER` `BSRR` write ensures
/// the output level is asserted once the output driver is active.
#[expect(
    clippy::inline_always,
    reason = "keeps Stage-0 warm-reset latch inline and stackless"
)]
#[inline(always)]
pub fn enable_and_latch_high<const PORT: u32, const PIN: u8>() {
    let (ahb_bit, bit, mode_mask, mode_out) = const {
        let pin = Pin::<PORT, PIN>::new();
        (
            pin.port().ahb_clock().bits(),
            pin.bit(),
            pin.mode_mask(),
            pin.mode(PinMode::Output),
        )
    };

    let ahb = RCC_BASE + rcc::AHBENR;
    let moder = PORT + GPIO_MODER;
    let bsrr = PORT + GPIO_BSRR;
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "ordered AHB clock enable, propagation read, and pre/post-MODER BSRR latch"
    )]
    // SAFETY: `PORT` and non-SWD `PIN` are compile-time verified by `Pin::new()`.
    // Only `PORT`'s AHB clock gate, `PIN`'s 2-bit `MODER` field, and `PIN`'s `BSRR`
    // set bit are modified.
    unsafe {
        write(ahb, read(ahb) | ahb_bit);
        // Dummy read + DSB guarantee AHB clock-gate propagation before
        // touching GPIO; otherwise BSRR can miss while MODER drives the pin LOW.
        let _ = read(ahb);
        cortex_m::asm::dsb();
        write(bsrr, bit);
        // Clear both MODER bits first: HK32F030MF4P6 resets GPIOA_MODER[15:0] to
        // 0xFFFC (analog `0b11`), so `|=` alone leaves the pin floating in analog mode.
        write(moder, (read(moder) & !mode_mask) | mode_out);
        write(bsrr, bit);
    }
}

/// Atomically drive the non-SWD pins in `MASK` (bits `0..=15`) high via `GPIOx_BSRR`.
#[inline]
pub fn set_pins<const PORT: u32, const MASK: u32>() {
    const {
        assert!(is_valid_gpio_port(PORT), "invalid HK32F030M GPIO port base");
        assert!(MASK <= 0xffff, "BSRR set mask must only touch pins 0..=15");
        assert!(
            match crate::regs::GpioPort::from_base(PORT) {
                Some(port) =>
                    crate::regs::is_swd_safe_1bit(port, crate::regs::RegisterUpdate::new(MASK, 0),),
                None => false,
            },
            "refusing to set protected SWD pin via GPIOx_BSRR"
        );
    }
    // SAFETY: `PORT` and SWD safety are validated at compile time.
    unsafe { write(PORT + GPIO_BSRR, MASK) };
}

/// Atomically drive the non-SWD pins in `MASK` (bits `0..=15`) low via `GPIOx_BRR`.
#[inline]
pub fn reset_pins<const PORT: u32, const MASK: u32>() {
    const {
        assert!(is_valid_gpio_port(PORT), "invalid HK32F030M GPIO port base");
        assert!(MASK <= 0xffff, "BRR reset mask must only touch pins 0..=15");
        assert!(
            match crate::regs::GpioPort::from_base(PORT) {
                Some(port) =>
                    crate::regs::is_swd_safe_1bit(port, crate::regs::RegisterUpdate::new(MASK, 0),),
                None => false,
            },
            "refusing to reset protected SWD pin via GPIOx_BRR"
        );
    }
    // SAFETY: `PORT` and SWD safety are validated at compile time.
    unsafe { write(PORT + GPIO_BRR, MASK) };
}

/// Read the raw input data register (`GPIOx_IDR`) for a compile-time validated GPIO port.
#[expect(
    clippy::inline_always,
    reason = "single-use bootloader helper avoids call overhead and keeps flash within budget"
)]
#[inline(always)]
#[must_use]
pub fn read_idr<const PORT: u32>() -> u32 {
    const {
        assert!(is_valid_gpio_port(PORT), "invalid HK32F030M GPIO port base");
    }
    // SAFETY: `PORT + GPIO_IDR` is a compile-time validated read-only GPIO register.
    unsafe { read(PORT + GPIO_IDR) }
}

/// Proof that the startup GPIO lock sequence completed successfully.
///
/// This proof cannot be constructed without completing the lock sequence.
pub struct PortsLocked(());

/// Lock pins on all four ports before handing control to an application.
///
/// Ports A and B must confirm the lock. C and D are sequenced without requiring
/// readback, as the vendor driver does not guarantee their lock readback.
///
/// # Safety
///
/// All GPIO clocks must be enabled, and the caller must exclusively own the
/// port configuration registers until control is handed off.
#[inline(always)]
#[must_use]
pub(super) unsafe fn lock_boot_ports() -> Option<PortsLocked> {
    use crate::regs::{
        GPIO_LCKR, GPIO_LCKR_ALL_PINS, GPIO_LCKR_LOCK_KEY, GPIOA_BASE, GPIOB_BASE, GPIOC_BASE,
        GPIOD_BASE,
    };
    let locked_val = GPIO_LCKR_LOCK_KEY | GPIO_LCKR_ALL_PINS;
    let mut port = GPIOA_BASE;
    while port <= GPIOD_BASE {
        let lckr = port + GPIO_LCKR;
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "the lock requires an ordered sequence of writes and reads"
        )]
        // SAFETY: startup has enabled all GPIO clocks. This is the vendor lock sequence.
        let r2 = unsafe {
            write(lckr, locked_val);
            write(lckr, GPIO_LCKR_ALL_PINS);
            write(lckr, locked_val);
            let _ = read(lckr);
            read(lckr)
        };
        if port < GPIOC_BASE && (r2 & locked_val) != locked_val {
            return None;
        }
        port += GPIOB_BASE - GPIOA_BASE;
    }
    Some(PortsLocked(()))
}
