//! HK32F030MF4P6 memory map, option-byte definitions, and typed peripheral
//! helpers.
//!
//! Chip-wide memory map and register definitions live in the shared `no_std`
//! [`hk32f030m`] platform crate; this module adds board-level pin constants
//! (`CHARGER_ENABLE_PIN`) and host option-byte/write-protection decoders.

pub mod protection;

pub use hk32f030m::memory::{
    EEPROM_END, EEPROM_START, FLASH_BASE, FLASH_END, FLASH_SIZE, INITIAL_MSP, MemoryArea,
    OPT_BYTES_BASE, OPT_BYTES_END, OPT_BYTES_WORD_END, PERIPH_START, SRAM_BASE, SRAM_END,
    SYSTEM_MEM_END, SYSTEM_MEM_START, VECTORS_LEN, classify_range, overlaps_u32, overlaps_u64,
};
pub use hk32f030m::regs::{
    FLASH_CR, FLASH_CR_FORBIDDEN_MASK, FLASH_CTRL_BASE, FLASH_CTRL_END, FLASH_OBR_ADDR,
    FLASH_OPTKEYR, FLASH_WRPR_ADDR, FlashCrOptionBits, GPIO_AFRH, GPIO_AFRL, GPIO_BASE, GPIO_BRR,
    GPIO_BSRR, GPIO_END, GPIO_LCKR, GPIO_MODER, GPIO_ODR, GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR,
    GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE, GpioAddress, GpioPin, GpioPort, GpioRegister,
    HK32_SWD_AFRL_MASK, HK32_SWD_MOD_MASK, HK32_SWD_MODER_AF, HK32_SWD_OTYPE_MASK, IOMUX_BASE,
    IOMUX_END, IWDG_BASE, IWDG_END, IWDG_KEY_RELOAD, IWDG_KR, OBR_OPTERR, OBR_RDPRT1, OBR_RDPRT2,
    OPT_KEY1, OPT_KEY2, RCC_BASE, RCC_END, RDP_UNLOCKED_HALFWORD, STM32_SWCLK_PIN, STM32_SWDIO_PIN,
    SWCLK_PIN, SWD_AFRH_MASK, SWD_MOD_MASK, SWD_MODER_AF, SWD_OTYPE_MASK, SWDIO_PIN, SYSCFG_BASE,
    SYSCFG_END,
};
pub use lcm_protocol::update::APP_WRITABLE_MASK as LOADER_PROTECTED;
pub use protection::{OptionBytes, WriteProtection};

/// `PC5` pin left as a floating input by the bootloader and blocked from being driven by apps.
///
/// The bootloader configures `PC5` as an input with no pull on every profile. On `ADV2`, the
/// published schematic ties it to `PD2`/`CHG_IN`; on V3.4/PintV boards the same configuration
/// preserves the hardware reset Hi-Z state.
pub const CHARGER_ENABLE_PIN: GpioPin = GpioPin::new(5);

#[cfg(test)]
mod tests;
