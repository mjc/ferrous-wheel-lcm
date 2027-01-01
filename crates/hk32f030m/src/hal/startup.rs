//! Compact RCC and GPIO configuration for polled firmware startup.

use super::mmio;
use crate::regs::{
    GPIO_AFRH, GPIO_AFRL, GPIO_MODER, GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR, GPIOA_BASE, GpioPort,
    PortConfig, RCC_BASE, RegisterUpdate, rcc,
};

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
        let tag = port << 6;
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

    /// Apply the RCC setup after HSI initialization.
    ///
    /// # Safety
    ///
    /// The caller must own RCC exclusively, with HSI enabled and ready and the
    /// flash timing configured for 32 MHz. Use during reset initialization.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "keep section selection at the call site"
    )]
    pub unsafe fn configure_clocks(&self) {
        // SAFETY: offset zero starts the validated RCC section.
        unsafe { apply_ops(0, RCC_BASE, 0, self.0.as_ptr()) }
    }

    /// Apply the first GPIO batch.
    ///
    /// # Safety
    ///
    /// The caller must own the GPIO configuration registers exclusively and
    /// all touched GPIO clocks must be enabled. Outputs must have been
    /// prepared for the board's electrical requirements.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "keep section selection at the call site"
    )]
    pub unsafe fn configure_first_gpio(&self) {
        // SAFETY: this is the start of the first validated GPIO section.
        unsafe {
            apply_ops(
                const { clock_section_len() },
                GPIOA_BASE,
                4,
                self.0.as_ptr(),
            );
        }
    }

    /// Apply the second GPIO batch.
    ///
    /// # Safety
    ///
    /// The caller must own the GPIO configuration registers exclusively and
    /// all touched GPIO clocks must be enabled. Outputs must have been
    /// prepared for the board's electrical requirements.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "keep section selection at the call site"
    )]
    pub unsafe fn configure_second_gpio(&self) {
        // SAFETY: the constructor records the start of the second GPIO section.
        unsafe { apply_ops(SECOND_GPIO, GPIOA_BASE, 4, self.0.as_ptr()) }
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
            mmio::write(
                address,
                (mmio::read(address) & !(clear << shift)) | (set << shift),
            );
        }
    }
}
