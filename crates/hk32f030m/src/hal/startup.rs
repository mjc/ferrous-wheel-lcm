//! Compact RCC and GPIO configuration for polled firmware startup.

use super::{
    clock::{self, BootPeripherals, ResetFlags},
    flash::MainFlash,
    gpio::{self, PortsLocked},
    mmio, system,
};
use crate::regs::{
    GPIO_AFRH, GPIO_AFRL, GPIO_MODER, GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR, GPIOA_BASE,
    GPIOB_BASE, GpioPort, PortConfig, RCC_BASE, RegisterUpdate, rcc,
};
use cortex_m::interrupt::CriticalSection;

/// Position of the GPIO port index in a packed record tag (`bits 7:6`).
const PORT_TAG_SHIFT: u32 = 6;
/// Further shift that turns the tag's port bits into a port address offset.
const PORT_ADDRESS_SHIFT: u32 = 4;

// One step of the port index must equal the GPIO register block stride.
const _: () = assert!((1 << PORT_TAG_SHIFT) << PORT_ADDRESS_SHIFT == GPIOB_BASE - GPIOA_BASE);

#[derive(Clone, Copy)]
struct Update {
    tag: u8,
    fields: RegisterUpdate,
}

impl Update {
    const fn clock(register: u32, clear: u32, set: u32) -> Self {
        assert!(register <= 0xfc && register.is_multiple_of(4));
        Self {
            tag: register.to_le_bytes()[0],
            fields: RegisterUpdate::new(clear, set),
        }
    }

    const fn packed_len(self) -> usize {
        let bytes = self.fields.clear().to_le_bytes();
        let mut len = 0;
        let mut lane = 0;
        while lane < bytes.len() {
            if bytes[lane] != 0 {
                len += RECORD_LEN;
            }
            lane += 1;
        }
        len
    }

    const fn encode(self, output: &mut [u8], mut offset: usize) -> usize {
        let clear = self.fields.clear().to_le_bytes();
        let set = self.fields.set().to_le_bytes();
        let mut lane = 0;
        while lane < clear.len() {
            if clear[lane] != 0 {
                let tag = self.tag | lane.to_le_bytes()[0];
                assert!(tag != END);
                output[offset] = tag;
                output[offset + 1] = clear[lane];
                output[offset + 2] = set[lane];
                offset += RECORD_LEN;
            }
            lane += 1;
        }
        offset
    }
}

/// An ordered update to one GPIO register, built from a checked pin configuration.
#[derive(Clone, Copy)]
pub struct GpioUpdate([Update; 6]);

impl GpioUpdate {
    /// Build the ordered register updates for a checked pin configuration.
    ///
    /// Pulls, alternate functions, output type and speed are configured before
    /// pin modes, so outputs are enabled only after their settings are ready.
    ///
    /// # Panics
    ///
    /// Panics if `PORT` is not an implemented GPIO port.
    #[must_use]
    pub const fn new<const PORT: u32>(config: PortConfig<PORT>) -> Self {
        #[expect(
            clippy::panic,
            reason = "reject unsupported ports during const evaluation"
        )]
        let port = match GpioPort::from_base(PORT) {
            Some(GpioPort::A) => 0,
            Some(GpioPort::B) => 1,
            Some(GpioPort::C) => 2,
            Some(GpioPort::D) => 3,
            None => panic!("unsupported GPIO port"),
        };
        let tag = port << PORT_TAG_SHIFT;
        Self([
            Update {
                tag: tag | GPIO_PUPDR.to_le_bytes()[0],
                fields: config.pupdr(),
            },
            Update {
                tag: tag | GPIO_AFRL.to_le_bytes()[0],
                fields: config.afrl(),
            },
            Update {
                tag: tag | GPIO_AFRH.to_le_bytes()[0],
                fields: config.afrh(),
            },
            Update {
                tag: tag | GPIO_OTYPER.to_le_bytes()[0],
                fields: config.otyper(),
            },
            Update {
                tag: tag | GPIO_OSPEEDR.to_le_bytes()[0],
                fields: config.ospeedr(),
            },
            Update {
                tag: tag | GPIO_MODER.to_le_bytes()[0],
                fields: config.moder(),
            },
        ])
    }
}

// Both alternate-function registers must survive the conversion from PortConfig.
const _: () = {
    use crate::regs::{AlternateFunction, GPIOC_BASE};

    let config = PortConfig::<GPIOC_BASE>::empty()
        .alternate::<0>(AlternateFunction::Af1)
        .alternate::<8>(AlternateFunction::Af1);
    let updates = GpioUpdate::new(config);
    assert!(updates.0[1].fields.clear() == config.afrl().clear());
    assert!(updates.0[1].fields.set() == config.afrl().set());
    assert!(updates.0[2].fields.clear() == config.afrh().clear());
    assert!(updates.0[2].fields.set() == config.afrh().set());
};

// HSI with undivided AHB/APB, a /8 flash clock and HSI-clocked USART1.
// Enabling clocks here does not configure GPIO or start USART1.
const CLOCK_SETUP: [Update; 5] = [
    Update::clock(
        rcc::FLASH_CLK_DIV,
        rcc::FLASH_CLK_DIV_MASK,
        rcc::FLASH_CLK_DIV_8,
    ),
    Update::clock(rcc::CFGR, rcc::CFGR_HSI_PRESCALER_MASK, 0),
    Update::clock(rcc::CFGR3, rcc::CFGR3_USART1SW_MASK, 0),
    Update::clock(rcc::AHBENR, rcc::AHBENR_GPIOA_TO_D, rcc::AHBENR_GPIOA_TO_D),
    Update::clock(rcc::APB2ENR, rcc::APB2ENR_USART1, rcc::APB2ENR_USART1),
];

const RECORD_LEN: usize = 3;
const END: u8 = 0xff;

const fn clock_section_len() -> usize {
    let mut len = 1;
    let mut i = 0;
    while i < CLOCK_SETUP.len() {
        len += CLOCK_SETUP[i].packed_len();
        i += 1;
    }
    len
}

const fn gpio_section_len(updates: &[GpioUpdate]) -> usize {
    let mut len = 1;
    let mut i = 0;
    while i < updates.len() {
        let mut register = 0;
        while register < updates[i].0.len() {
            len += updates[i].0[register].packed_len();
            register += 1;
        }
        i += 1;
    }
    len
}

/// Offset of the second GPIO batch in a startup plan.
#[must_use]
pub const fn second_gpio_offset(first: &[GpioUpdate]) -> usize {
    clock_section_len() + gpio_section_len(first)
}

/// Storage needed by a startup plan with these ordered GPIO updates.
#[must_use]
pub const fn startup_plan_len(first: &[GpioUpdate], second: &[GpioUpdate]) -> usize {
    clock_section_len() + gpio_section_len(first) + gpio_section_len(second)
}

const fn encode_gpio<const N: usize>(
    bytes: &mut [u8; N],
    mut offset: usize,
    updates: &[GpioUpdate],
) -> usize {
    let mut i = 0;
    while i < updates.len() {
        let mut register = 0;
        while register < updates[i].0.len() {
            offset = updates[i].0[register].encode(bytes, offset);
            register += 1;
        }
        i += 1;
    }
    offset + 1
}

/// Exclusive access to startup hardware from the image reset entry.
pub struct ResetEntry(MainFlash);

impl ResetEntry {
    /// Mask interrupts and claim reset hardware.
    ///
    /// # Safety
    ///
    /// Call once at image entry with exclusive access to the startup
    /// peripherals and idle, readable main flash, in privileged thread mode
    /// using `MSP`. No earlier flash views may survive entry. Keep interrupts
    /// masked and preserve that ownership and stack mode until image handoff.
    #[inline]
    #[must_use]
    pub unsafe fn claim() -> Self {
        system::disable_interrupts();
        // SAFETY: the reset contract transfers unique ownership of main flash.
        Self(unsafe { MainFlash::claim() })
    }
}

/// A clock setup and two independently applied batches of GPIO updates.
///
/// Each batch preserves the caller's register order and applies populated byte
/// lanes from low to high. Packed records and MMIO addresses stay private.
pub struct StartupPlan<const N: usize, const SECOND_GPIO: usize>([u8; N]);

impl<const N: usize, const SECOND_GPIO: usize> StartupPlan<N, SECOND_GPIO> {
    /// Compile the fixed clock setup and the two GPIO batches into one table.
    ///
    /// # Panics
    ///
    /// Panics if the const parameters differ from [`startup_plan_len`] and
    /// [`second_gpio_offset`].
    #[must_use]
    pub const fn new(first: &[GpioUpdate], second: &[GpioUpdate]) -> Self {
        assert!(N == startup_plan_len(first, second));
        let mut bytes = [END; N];
        let mut offset = 0;
        let mut i = 0;
        while i < CLOCK_SETUP.len() {
            offset = CLOCK_SETUP[i].encode(&mut bytes, offset);
            i += 1;
        }
        let second_gpio_offset = encode_gpio(&mut bytes, offset + 1, first);
        encode_gpio(&mut bytes, second_gpio_offset, second);
        assert!(SECOND_GPIO == second_gpio_offset);
        Self(bytes)
    }

    /// Start the polled peripherals and apply the first GPIO batch.
    ///
    /// The callback prepares initial output levels after the GPIO clocks are
    /// ready and before the first batch can enable output drivers.
    ///
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "specialize the startup plan and keep stage 1 within its flash slot"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "ordered clock, peripheral, and GPIO startup"
    )]
    pub fn begin(
        &self,
        entry: ResetEntry,
        clock_wait_limit: u32,
        preset_outputs: impl FnOnce(),
    ) -> FirstGpioReady<'_, N, SECOND_GPIO> {
        // SAFETY: ResetEntry owns the reset hardware in polled mode. The plan
        // initializes HSI before selecting it and the clocks before their users.
        let (reset, peripherals) = unsafe {
            let reset = ResetFlags::take();
            clock::init_hsi_32mhz(clock_wait_limit);
            apply_ops(0, RCC_BASE, 0, self.0.as_ptr());
            clock::wait_for_hsi_clock(clock_wait_limit);
            (reset, BootPeripherals::initialize_32mhz())
        };
        preset_outputs();
        // SAFETY: the clock setup enabled GPIO and this is the first batch.
        unsafe {
            apply_ops(
                const { clock_section_len() },
                GPIOA_BASE,
                PORT_ADDRESS_SHIFT,
                self.0.as_ptr(),
            );
        }
        FirstGpioReady {
            plan: self,
            hardware: PolledHardware {
                peripherals,
                reset,
                flash: entry.0,
            },
        }
    }
}

/// Clocked peripherals and the first GPIO batch, awaiting the second batch.
pub struct FirstGpioReady<'a, const N: usize, const SECOND_GPIO: usize> {
    plan: &'a StartupPlan<N, SECOND_GPIO>,
    hardware: PolledHardware,
}

impl<const N: usize, const SECOND_GPIO: usize> FirstGpioReady<'_, N, SECOND_GPIO> {
    /// The reset flags captured at the start of initialization.
    #[must_use]
    pub const fn reset_flags(&self) -> ResetFlags {
        self.hardware.reset
    }

    /// The tick and UART are already available while waiting to finish GPIO.
    #[must_use]
    pub const fn peripherals(&self) -> &BootPeripherals {
        &self.hardware.peripherals
    }

    /// Preset output levels and apply the second GPIO batch.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "specialize the startup plan and keep stage 1 within its flash slot"
    )]
    pub fn finish(self, preset_outputs: impl FnOnce()) -> PolledHardware {
        preset_outputs();
        // SAFETY: the first phase enabled GPIO, and the private plan retains
        // the validated offset of the second batch.
        unsafe {
            apply_ops(
                SECOND_GPIO,
                GPIOA_BASE,
                PORT_ADDRESS_SHIFT,
                self.plan.0.as_ptr(),
            );
        }
        self.hardware
    }
}

/// The configured polling peripherals and GPIO from both startup batches.
pub struct PolledHardware {
    peripherals: BootPeripherals,
    flash: MainFlash,
    reset: ResetFlags,
}

impl PolledHardware {
    /// The reset flags captured at the start of initialization.
    #[must_use]
    pub const fn reset_flags(&self) -> ResetFlags {
        self.reset
    }

    /// The configured polling tick and UART.
    #[must_use]
    pub const fn peripherals(&self) -> &BootPeripherals {
        &self.peripherals
    }

    /// Borrow main flash for an update.
    #[inline]
    pub fn flash(&mut self) -> &mut MainFlash {
        &mut self.flash
    }

    /// Use the polling peripherals while holding exclusive access to flash.
    #[inline]
    pub fn peripherals_and_flash(&mut self) -> (&BootPeripherals, &mut MainFlash) {
        (&self.peripherals, &mut self.flash)
    }

    /// Provide the critical section already established at image entry.
    #[inline]
    #[must_use]
    pub fn critical_section(&self) -> CriticalSection {
        // SAFETY: the startup contract keeps IRQs masked until image handoff.
        unsafe { CriticalSection::new() }
    }

    /// Lock the GPIO configuration before handing off to the next image.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "specialize the startup plan and keep stage 1 within its flash slot"
    )]
    #[must_use]
    pub fn lock_gpio(&self) -> Option<PortsLocked> {
        // SAFETY: the plan enabled all GPIO clocks and owns their configuration.
        unsafe { gpio::lock_boot_ports() }
    }
}

#[inline(never)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "walk and apply a validated startup table"
)]
unsafe fn apply_ops(offset: usize, base: u32, port_shift: u32, table: *const u8) {
    // SAFETY: each caller passes a validated sentinel-terminated section and
    // its matching address encoding. The public methods require ownership of
    // those peripherals and their clocks to be enabled when needed.
    unsafe {
        let mut cursor = table.add(offset);
        loop {
            let tag = *cursor;
            if tag == END {
                break;
            }
            let tag = u32::from(tag);
            let clear = u32::from(*cursor.add(1));
            let set = u32::from(*cursor.add(2));
            cursor = cursor.add(RECORD_LEN);
            let address = base | ((tag & 0xc0) << port_shift) | (tag & 0x3c);
            let shift = (tag & 3) << 3;
            let current = mmio::read(address);
            // Only change configured bits that differ from their requested level.
            // Inherited GPIO may be locked, so do not write matching registers.
            let changed_bits = (current ^ (set << shift)) & (clear << shift);
            if changed_bits != 0 {
                mmio::write(address, current ^ changed_bits);
            }
        }
    }
}
