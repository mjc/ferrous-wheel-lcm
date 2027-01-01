//! Static ARMv6-M (Thumb-1) safety verifier for `HK32F030MF4P6` firmware.
//!
//! This module inspects compiled machine-code binaries **before** they are
//! flashed onto the board. Its goal is to catch accidental hardware-bricking
//! mistakes in normal C and Rust builds without needing the microcontroller's
//! source code or a specific compiler.
//!
//! # Why these rules exist
//!
//! On an embedded microcontroller, hardware settings are controlled by writing
//! to special memory addresses (**memory-mapped I/O**, or MMIO). A stray write
//! can lock the chip permanently or turn on a power switch at the wrong time:
//!
//! - **Option Bytes (`0x1FFF_F800..0x1FFF_F818`) and `RDP2` lockout:**
//!   Option Bytes store chip-wide non-volatile settings, including readout
//!   protection (`RDP`). Setting `RDP2` permanently disables the debug port
//!   and cannot be undone. Every firmware image is forbidden from referencing
//!   Option Byte addresses (`OB0..=OB5`), the unlock register
//!   (`FLASH_OPTKEYR`), the STM32F4 unlock keys, or the option-byte control
//!   bits in `FLASH_CR` (`OPTPG`, `OPTER`, `OPTWRE`, `OBL_LAUNCH`).
//!
//!   Factory calibration values such as HSI clock trim live just after `OB5`
//!   (for example at `0x1FFF_F820`), so standalone firmware is still allowed
//!   to hold read-only address constants past `0x1FFF_F818`. Any actual write
//!   anywhere in `0x1FFF_F800..0x2000_0000` is rejected.
//!
//! - **SWD debug pins (`PB5` SWCLK, `PD5` SWDIO, and `PA13`/`PA14`):**
//!   SWD (Serial Wire Debug) is the two-wire connection the ST-Link programmer
//!   uses to inspect and reflash the chip. If firmware reconfigures those pins
//!   as ordinary GPIOs or remaps their alternate function, future SWD access
//!   is locked out. [`Policy::Standalone`] allows normal GPIO setup while
//!   rejecting changes to those pins' `MODER`, `OSPEEDR`, `PUPDR`, `OTYPER`,
//!   or `AFRL`/`AFRH` fields. (`GPIOx_LCKR` stays allowed so standalone
//!   loaders can lock those pins in place.)
//!
//! - **`PC5` protection (apps only):**
//!   The bootloader leaves `PC5` as a floating input on every profile. Applications
//!   share port C with the front and rear lights (`PC6`/`PC7`), so [`Policy::App`]
//!   rejects `GPIOC_ODR` (which overwrites all 16 pins at once) and permits
//!   `GPIOC_BSRR` only when a known constant value does not set `PC5` (`1 << 5`).
//!
//! - **Independent Watchdog (`IWDG_KR = 0xAAAA`, apps only):**
//!   Once enabled, the watchdog resets the chip unless software periodically
//!   writes the reload key `0xAAAA` ("petting the watchdog"). [`Policy::App`]
//!   allows that exact write and rejects unlocking (`0x5555`) or changing any
//!   other `IWDG` register.
//!
//! # Policies: `Standalone` vs `App`
//!
//! - [`Policy::Standalone`] applies to cold-boot images (the `lcm-bootloader`
//!   bootloader or regular C/ALCM firmware) that initialize clocks and pins
//!   themselves. It enforces Option Byte and SWD-pin safety.
//! - [`Policy::App`] allows EEPROM and clock gate access while blocking main flash writes,
//!   any GPIO configuration register, `GPIOC_ODR`, and `GPIOC_BSRR` values that
//!   may set `PC5` HIGH, and non-reload `IWDG` writes. `IOMUX`
//!   (`0x4001_7c00..0x4001_8000`) is
//!   forbidden in both policies to close the `PB5`/`PD5` SWD pinmux gap.
//!
//! # How the analysis works
//!
//! [`verify_binary`] runs in four small steps:
//!
//! 1. **Locate code bounds** (`Image::new`): validates image length and
//!    address bounds, reads the Cortex-M0 vector table to find the earliest
//!    code address, and trims trailing erased `0xFF` flash bytes.
//! 2. **Pass 1 — Map literal pools and basic blocks**
//!    (`collect_pools_and_blocks`): decodes instructions via `super::thumb`
//!    to mark 4-byte PC-relative constant tables (literal pools) and
//!    basic-block entry points (interrupt handlers, branch targets, and the
//!    instruction immediately after a branch or call).
//! 3. **Pass 2 — Scan forbidden constants** (`scan_forbidden_constants`):
//!    checks every 4-byte-aligned literal-pool word and non-code data word for
//!    forbidden addresses and unlock keys. Non-pool instruction pairs are
//!    skipped so adjacent Thumb-1 opcodes cannot produce false positives.
//! 4. **Pass 3 — Walk basic blocks** (`scan_thumb_blocks`): steps through
//!    each basic block with a small abstract register file (`KnownValue`)
//!    tracking constants and read-modify-write (RMW) bitmasks, resetting
//!    state at block boundaries and clearing unknown indirect-call state. It
//!    checks every store (`STR`/`STRH`/`STRB`/`STMIA`) and common helper-call
//!    argument conventions (`write(reg, val)` and `field(reg, mask, val)`).
//!    Narrow accesses that overlap protected flash or GPIO register words are
//!    rejected so byte-lane and unaligned writes cannot bypass register rules.
//!
//! # What this verifier does NOT guarantee
//!
//! This is a fast **static safety net** for normal compiler output, not a
//! sandbox against deliberate obfuscation. It does not track register values
//! across basic-block branches, resolve indirect function-pointer tables, or
//! simulate arbitrary runtime-synthesized addresses.

use super::thumb::{self, AluOp, ArithOp, CallKind, ExtendOp, Insn, LowRegList, Reg, ShiftOp};
use crate::chip::{
    CHARGER_ENABLE_PIN, FLASH_CR, FLASH_CTRL_BASE, FLASH_CTRL_END, FLASH_OPTKEYR,
    FlashCrOptionBits, GPIO_AFRH, GPIO_AFRL, GPIO_BASE, GPIO_BSRR, GPIO_END, GPIO_MODER, GPIO_ODR,
    GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR, GpioAddress, GpioPort, GpioRegister, HK32_SWD_AFRL_MASK,
    HK32_SWD_MOD_MASK, HK32_SWD_MODER_AF, HK32_SWD_OTYPE_MASK, IOMUX_BASE, IOMUX_END, IWDG_BASE,
    IWDG_END, IWDG_KEY_RELOAD, IWDG_KR, OPT_BYTES_BASE, OPT_BYTES_END, OPT_BYTES_WORD_END,
    PERIPH_START, RCC_BASE, RCC_END, SWD_AFRH_MASK, SWD_MOD_MASK, SWD_MODER_AF, SWD_OTYPE_MASK,
    SYSCFG_BASE, SYSCFG_END, VECTORS_LEN, overlaps_u32,
};
use hk32f030m::regs::{flash, rcc};
use std::fmt;
use vesc_protocol::LeReader;

/// `FLASH_CR` bits permitted in [`Policy::App`] for data EEPROM erase/lock.
const APP_ALLOWED_FLASH_CR_BITS: u32 = flash::CR_STRT | flash::CR_LOCK;
/// `FLASH_KEYR` (`0x4002_2004`) address.
const FLASH_KEYR: u32 = FLASH_CTRL_BASE + flash::KEYR;
/// `FLASH_SR` (`0x4002_200C`) address.
const FLASH_SR: u32 = FLASH_CTRL_BASE + flash::SR;
/// `FLASH_AR` (`0x4002_2014`) address.
const FLASH_AR: u32 = FLASH_CTRL_BASE + flash::AR;
/// `FLASH_ECR` (`0x4002_2070`) address.
const FLASH_ECR: u32 = FLASH_CTRL_BASE + flash::ECR;
/// `FLASH_ECR` bits permitted in [`Policy::App`] (data EEPROM only; excludes main-flash `ECR_BPG`).
const APP_ALLOWED_FLASH_ECR_BITS: u32 = flash::ECR_EEPROM_ER | flash::ECR_EEPROM_BPG;
/// `RCC_AHBENR` (`0x4002_1014`) address.
const RCC_AHBENR: u32 = RCC_BASE + rcc::AHBENR;
/// `RCC_APB2ENR` (`0x4002_1018`) address.
const RCC_APB2ENR: u32 = RCC_BASE + rcc::APB2ENR;

/// STM32F4 Option Byte unlock keys (defensively forbidden in all policies).
const STM32F4_OPT_KEY1: u32 = 0x0819_2a3b;
const STM32F4_OPT_KEY2: u32 = 0x4c5d_6e7f;
const MMIO_PERIPHERAL_END: u32 = 0x6000_0000;
const PPB_BASE: u32 = 0xe000_0000;
const PPB_END: u32 = 0xe010_0000;

/// Safety policy applied to a Cortex-M0 firmware image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Cold-boot standalone firmware (regular C/ALCM firmware or `lcm-bootloader`).
    ///
    /// Allows normal clock and GPIO initialization while blocking Option Byte
    /// writes, `FLASH_CR` option-byte bits, and SWD debug pin reconfiguration
    /// (`PB5`, `PD5`, `PA13`, `PA14`).
    Standalone,
    /// Combined App and application image linked at `update::APP_BASE`.
    ///
    /// Allows RCC clock gates and FLASH controller accesses needed for data
    /// EEPROM, while blocking main-flash programming and all unsafe controls.
    App,
}

impl Policy {
    /// Return `true` when checking a loader-launched application .
    #[must_use]
    pub const fn is_app(self) -> bool {
        match self {
            Self::Standalone => false,
            Self::App => true,
        }
    }
}

/// Peripheral block off-limits to [`Policy::App`] (or all images for [`Self::Iomux`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppPeripheral {
    /// Flash memory controller (`0x4002_2000..0x4002_2400`).
    FlashCtrl,
    /// Reset and Clock Control (`0x4002_1000..0x4002_1400`).
    Rcc,
    /// System configuration controller (`SYSCFG`, `0x4001_0000..0x4001_0400`).
    Syscfg,
    /// HK32F030M pin multiplexer (`IOMUX`, `0x4001_7c00..0x4001_8000`).
    Iomux,
}

impl fmt::Display for AppPeripheral {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::FlashCtrl => "FLASH controller",
            Self::Rcc => "RCC",
            Self::Syscfg => "SYSCFG",
            Self::Iomux => "IOMUX",
        };
        f.write_str(name)
    }
}

/// Specific reason [`verify_binary`] rejected a firmware image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuditError {
    /// Image has fewer than 8 bytes, so it cannot hold a Cortex-M0 vector table.
    #[error("firmware binary is too short ({len} bytes; need at least 8)")]
    BinaryTooShort {
        /// Actual image size in bytes.
        len: usize,
    },
    /// `base + bytes.len()` overflowed a 32-bit address.
    #[error("firmware address range overflows 32 bits (base {base:#010x}, length {len})")]
    AddressRangeOverflow {
        /// Load address of the first image byte.
        base: u32,
        /// Image length in bytes.
        len: usize,
    },
    /// A store address plus access width overflowed `u32`.
    #[error("store at {pc:#010x} overflows address {addr:#010x} (+{width} bytes)")]
    StoreAddressOverflow {
        /// Address of the offending instruction.
        pc: u32,
        /// Base address of the store.
        addr: u32,
        /// Store width in bytes (`1`, `2`, or `4`).
        width: u32,
    },
    /// A literal-pool or data word holds an Option Bytes address (`OB0..=OB5`).
    #[error("forbidden HK32 Option Bytes address constant {value:#010x} at {addr:#010x}")]
    ForbiddenOptionBytesConstant {
        /// Address inside the image containing the word.
        addr: u32,
        /// Offending 32-bit constant.
        value: u32,
    },
    /// A literal-pool or data word holds `FLASH_OPTKEYR` (`0x4002_2008`).
    #[error("forbidden FLASH_OPTKEYR address constant {value:#010x} at {addr:#010x}")]
    ForbiddenOptKeyRegConstant {
        /// Address inside the image containing the word.
        addr: u32,
        /// Offending 32-bit constant.
        value: u32,
    },
    /// A literal-pool or data word holds `OPT_KEY1` or `OPT_KEY2`.
    #[error("forbidden HK32 Option Byte unlock key {value:#010x} at {addr:#010x}")]
    ForbiddenOptUnlockKeyConstant {
        /// Address inside the image containing the word.
        addr: u32,
        /// Offending 32-bit unlock key word.
        value: u32,
    },
    /// A firmware app contains a literal-pool/data reference to a restricted peripheral.
    #[error("app contains forbidden {peripheral} address {value:#010x} at {addr:#010x}")]
    ForbiddenAppPeripheralConstant {
        /// Restricted peripheral block.
        peripheral: AppPeripheral,
        /// Address inside the image containing the word.
        addr: u32,
        /// Offending 32-bit address constant.
        value: u32,
    },
    /// An instruction stores into Option Bytes (`0x1FFF_F800..0x2000_0000`).
    #[error("forbidden write to HK32 Option Bytes ({addr:#010x}) at {pc:#010x}")]
    ForbiddenOptionBytesWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// An instruction stores into `FLASH_OPTKEYR` (`0x4002_2008`).
    #[error("forbidden write to FLASH_OPTKEYR ({addr:#010x}) at {pc:#010x}")]
    ForbiddenOptKeyRegWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// A firmware app writes to `FLASH_CR` (`0x4002_2010`).
    #[error("app attempts forbidden write to FLASH_CR ({addr:#010x}) at {pc:#010x}")]
    ForbiddenAppFlashCrWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// A standalone image sets Option Byte control bits in `FLASH_CR`.
    #[error("forbidden FLASH_CR option-byte write ({bits:?}) at {pc:#010x}")]
    ForbiddenFlashCrOptionBits {
        /// Address of the offending instruction.
        pc: u32,
        /// Offending Option Byte control bits set by the store.
        bits: FlashCrOptionBits,
    },
    /// A firmware app writes to a restricted peripheral block.
    #[error("app attempts forbidden write to {peripheral} ({addr:#010x}) at {pc:#010x}")]
    ForbiddenAppPeripheralWrite {
        /// Restricted peripheral block.
        peripheral: AppPeripheral,
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// A firmware app performs an `IWDG` write other than `IWDG_KR = 0xAAAA`.
    #[error("app attempts forbidden write to IWDG ({addr:#010x}) at {pc:#010x}")]
    ForbiddenAppIwdgWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// A firmware app writes to a GPIO configuration or lock register.
    #[error("app attempts forbidden GPIO reconfiguration ({addr:#010x}) at {pc:#010x}")]
    ForbiddenAppGpioConfigWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// A firmware app writes to `GPIOC_ODR`, which could drive `PC5` HIGH or fight `CHG_IN`.
    #[error("app attempts forbidden GPIOC_ODR write ({addr:#010x}) at {pc:#010x}")]
    ForbiddenAppGpiocOdrWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// A firmware app writes a value to `GPIOC_BSRR` that may set `PC5` HIGH.
    #[error("app attempts forbidden GPIOC_BSRR write (may set PC5 charge gate) at {pc:#010x}")]
    ForbiddenAppGpiocBsrrWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// A byte or halfword store overlaps a GPIO configuration register word.
    #[error("partial GPIO configuration write ({addr:#010x}) at {pc:#010x}")]
    ForbiddenPartialGpioWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Store destination address.
        addr: u32,
    },
    /// A standalone image directly overwrites a protected SWD pin configuration field.
    #[error("forbidden {register} write ({value:#010x}) reconfigures {pin_name} at {pc:#010x}")]
    ForbiddenSwdWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Human-readable SWD pin label (e.g. `"PB5 (SWCLK)"`).
        pin_name: &'static str,
        /// GPIO configuration register written.
        register: GpioRegister,
        /// Constant value written to the register.
        value: u32,
    },
    /// A standalone image modifies a protected SWD pin field via read-modify-write.
    #[error("forbidden {register} RMW modifies {pin_name} at {pc:#010x}")]
    ForbiddenSwdReadModifyWrite {
        /// Address of the offending instruction.
        pc: u32,
        /// Human-readable SWD pin label (e.g. `"PD5 (SWDIO)"`).
        pin_name: &'static str,
        /// GPIO configuration register modified.
        register: GpioRegister,
    },
}

/// Verify an ARMv6-M binary image loaded at `base` against `policy`.
///
/// See the [module documentation](self) for the rules, analysis passes, and
/// limitations.
///
/// # Errors
///
/// Returns an [`AuditError`] if the image is too short, overflows the 32-bit
/// address space, contains a forbidden constant/key, or performs a forbidden
/// memory store or helper call under `policy`.
pub fn verify_binary(policy: Policy, base: u32, bytes: &[u8]) -> Result<(), AuditError> {
    let image = Image::new(base, bytes)?;
    let map = collect_pools_and_blocks(&image);
    scan_forbidden_constants(policy, &image, &map.is_pool)?;
    scan_thumb_blocks(policy, &image, &map)
}

// ---------------------------------------------------------------------------
// Validated binary view and address conversion helpers
// ---------------------------------------------------------------------------

mod abstract_val;
mod callee;
mod image;
mod policy;

use abstract_val::{KnownValue, ModifiedRegister, RegFile, eval_add_sub, step_pure_alu};
use callee::{CalleeSavedSet, CalleeSummary, prove_callee_summary};
use image::{Image, ImageMap, collect_pools_and_blocks, scan_forbidden_constants};
use policy::scan_thumb_blocks;

#[cfg(test)]
use abstract_val::{eval_alu_reg, eval_extend, eval_shift_imm};
#[cfg(test)]
use image::MAX_VECTOR_SLOTS;

#[cfg(test)]
#[path = "../audit_tests.rs"]
mod tests;
