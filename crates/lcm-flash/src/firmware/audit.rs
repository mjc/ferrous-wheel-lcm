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
//!   On V3.4 hardware `PC5` drives the charge optocoupler/relay coil; on `PintV`
//!   it is held LOW until per-kit continuity is verified; on `ADV2` the published
//!   schematic ties `PC5` to `PD2`/`CHG_IN` so the bootloader leaves it a floating
//!   input. Applications share port C with the front and rear lights (`PC6`/`PC7`),
//!   so [`Policy::App`] rejects `GPIOC_ODR` (which overwrites all 16 pins at
//!   once) and allows `GPIOC_BSRR` only for known constant values whose `PC5`
//!   set bit (`1 << 5`) is `0` on every profile.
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
//!   any GPIO configuration register, `GPIOC_ODR`, `PC5` via `GPIOC_BSRR`, and
//!   non-reload `IWDG` writes. `IOMUX` (`0x4001_7c00..0x4001_8000`) is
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
//!    state at block boundaries and caller-saved registers across calls. It
//!    checks every store (`STR`/`STRH`/`STRB`/`STMIA`) and common helper-call
//!    argument conventions (`write(reg, val)` and `field(reg, mask, val)`).
//!
//! # What this verifier does NOT guarantee
//!
//! This is a fast **static safety net** for normal compiler output, not a
//! sandbox against deliberate obfuscation. It does not track register values
//! across basic-block branches, resolve indirect function-pointer tables, or
//! simulate arbitrary runtime-synthesized addresses.

use super::thumb::{self, AluOp, ExtendOp, Insn, LowRegList, Reg, ShiftOp};
use crate::chip::{
    CHARGER_ENABLE_PIN, FLASH_CR, FLASH_CTRL_BASE, FLASH_CTRL_END, FLASH_OPTKEYR,
    FlashCrOptionBits, GPIO_BASE, GPIO_END, GpioAddress, GpioPort, GpioRegister,
    HK32_SWD_AFRL_MASK, HK32_SWD_MOD_MASK, HK32_SWD_MODER_AF, HK32_SWD_OTYPE_MASK, IOMUX_BASE,
    IOMUX_END, IWDG_BASE, IWDG_END, IWDG_KEY_RELOAD, IWDG_KR, OPT_BYTES_BASE, OPT_BYTES_END,
    OPT_BYTES_WORD_END, RCC_BASE, RCC_END, SWD_AFRH_MASK, SWD_MOD_MASK, SWD_MODER_AF,
    SWD_OTYPE_MASK, SYSCFG_BASE, SYSCFG_END, VECTORS_LEN, overlaps_u32,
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
    if image.code_end <= image.code_start + 2 {
        return Ok(());
    }
    scan_thumb_blocks(policy, &image, &map)
}

// ---------------------------------------------------------------------------
// Validated binary view and address conversion helpers
// ---------------------------------------------------------------------------

/// Maximum number of 4-byte Cortex-M0 vector table slots (`16` system + `32` IRQs).
const MAX_VECTOR_SLOTS: usize = VECTORS_LEN / 4;

/// Read-only view of a validated firmware image and its discovered code range.
struct Image<'a> {
    base: u32,
    end: u32,
    bytes: &'a [u8],
    code_start: usize,
    code_end: usize,
}

impl<'a> Image<'a> {
    fn new(base: u32, bytes: &'a [u8]) -> Result<Self, AuditError> {
        if bytes.len() < 8 {
            return Err(AuditError::BinaryTooShort { len: bytes.len() });
        }
        let end = u32::try_from(bytes.len())
            .ok()
            .and_then(|len| base.checked_add(len))
            .ok_or(AuditError::AddressRangeOverflow {
                base,
                len: bytes.len(),
            })?;

        let code_start = detect_code_start(base, end, bytes);
        let code_end = trim_trailing_erased(bytes, code_start);
        Ok(Self {
            base,
            end,
            bytes,
            code_start,
            code_end,
        })
    }

    fn read_u32_le(&self, off: usize) -> Option<u32> {
        LeReader::new(self.bytes.get(off..)?).read_u32().ok()
    }

    fn offset_to_addr(&self, off: usize) -> u32 {
        self.base + u32::try_from(off).unwrap_or(0)
    }

    /// Convert a target address into an image offset if `[addr, addr + size)`
    /// lies completely within the loaded binary.
    fn addr_to_offset(&self, addr: u32, size: u32) -> Option<usize> {
        let range_end = addr.checked_add(size)?;
        if addr < self.base || range_end > self.end {
            return None;
        }
        usize::try_from(addr - self.base).ok()
    }

    /// Convert a Thumb branch target address into an offset inside the code range.
    fn code_addr_to_offset(&self, addr: u32) -> Option<usize> {
        let off = self.addr_to_offset(addr, 1)?;
        (off >= self.code_start && off < self.code_end).then_some(off)
    }

    fn decode_at(&self, off: usize) -> (Insn, usize) {
        let slice = self.bytes.get(off..self.code_end).unwrap_or(&[]);
        thumb::decode(self.offset_to_addr(off), slice)
    }

    /// Yield the Thumb entry addresses (with bit 0 cleared) from vector slots `1..`
    /// or the single header `entry_pc` for `FWBL`/`FWB2` and `PVAPP004` images.
    fn exception_targets(&self) -> Vec<u32> {
        if self.bytes.starts_with(lcm_protocol::update::APP_MARKER) {
            return vec![self.base + 8];
        }
        if self
            .bytes
            .starts_with(lcm_protocol::update::BL_SLOT_A_MAGIC)
            || self
                .bytes
                .starts_with(lcm_protocol::update::BL_SLOT_B_MAGIC)
        {
            return self
                .read_u32_le(4)
                .filter(|&v| v & 1 == 1)
                .map(|v| v & !1)
                .into_iter()
                .collect();
        }
        let shim_vlen = hk32f030m::SHIM_VECTORS_LEN;
        if self.bytes.get(shim_vlen..shim_vlen + 8)
            == Some(lcm_protocol::update::SHIM_MARKER.as_slice())
        {
            return exception_targets(&self.bytes[..shim_vlen]).collect();
        }
        exception_targets(self.bytes).collect()
    }
}

/// On Cortex-M0, vector slot 0 is the initial stack pointer; slots `1..` are
/// Thumb function addresses whose lowest bit (`& 1`) must be `1`.
fn exception_targets(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let count = (bytes.len() / 4).min(MAX_VECTOR_SLOTS);
    let mut reader = LeReader::new(bytes);
    let _ = reader.read_u32();
    (1..count)
        .filter_map(move |_| reader.read_u32().ok())
        .filter(|vec| vec & 1 == 1)
        .map(|vec| vec & !1)
}

/// Locate the earliest code offset for vectored, `PVAPP004`, or `FWBL`/`FWB2` images.
fn detect_code_start(base: u32, end: u32, bytes: &[u8]) -> usize {
    if bytes.starts_with(lcm_protocol::update::APP_MARKER) {
        return lcm_protocol::update::APP_CODE_OFFSET;
    }
    if bytes.starts_with(lcm_protocol::update::BL_SLOT_A_MAGIC)
        || bytes.starts_with(lcm_protocol::update::BL_SLOT_B_MAGIC)
    {
        if let Some(entry) = bytes
            .get(4..8)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .map(u32::from_le_bytes)
            .filter(|&v| v & 1 == 1)
        {
            let target = entry & !1;
            if target >= base.wrapping_add(16) && target < end {
                return usize::try_from(target - base)
                    .unwrap_or(lcm_protocol::update::BL_HEADER_LEN);
            }
        }
        return lcm_protocol::update::BL_HEADER_LEN;
    }
    let shim_vlen = hk32f030m::SHIM_VECTORS_LEN;
    if bytes.get(shim_vlen..shim_vlen + 8) == Some(lcm_protocol::update::SHIM_MARKER.as_slice()) {
        return shim_vlen + 8;
    }
    let earliest = exception_targets(bytes)
        .filter(|&target| target >= base + 8 && target < end)
        .filter_map(|target| usize::try_from(target - base).ok())
        .min();
    earliest.map_or(8, |off| off & !1)
}

/// Ignore trailing erased flash padding (`0xFF`), keeping an even halfword length.
fn trim_trailing_erased(bytes: &[u8], min_len: usize) -> usize {
    let mut end = bytes.len();
    while end > min_len && bytes[end - 1] == 0xff {
        end -= 1;
    }
    (end + 1).min(bytes.len()) & !1
}

// ---------------------------------------------------------------------------
// Pass 1: literal-pool and basic-block boundary discovery
// ---------------------------------------------------------------------------

/// Byte-indexed classification produced by Pass 1.
struct ImageMap {
    /// `true` at bytes belonging to a 4-byte PC-relative literal-pool constant.
    is_pool: Vec<bool>,
    /// `true` at the start of a basic block (where register state must reset).
    is_block: Vec<bool>,
}

impl ImageMap {
    fn new(len: usize) -> Self {
        Self {
            is_pool: vec![false; len],
            is_block: vec![false; len],
        }
    }

    fn mark_pool(&mut self, image: &Image<'_>, pool_addr: u32) {
        if let Some(off) = image.addr_to_offset(pool_addr, 4) {
            self.is_pool[off..off + 4].fill(true);
        }
    }

    fn mark_block(&mut self, image: &Image<'_>, target: Option<u32>) {
        if let Some(off) = target.and_then(|addr| image.code_addr_to_offset(addr)) {
            self.is_block[off] = true;
        }
    }
}

/// Pass 1: decode instructions to mark literal-pool words and basic-block entries.
fn collect_pools_and_blocks(image: &Image<'_>) -> ImageMap {
    let mut map = ImageMap::new(image.bytes.len());
    if image.code_start < image.bytes.len() {
        map.is_block[image.code_start] = true;
    }

    // Every exception/interrupt vector enters a fresh basic block.
    for target in image.exception_targets() {
        map.mark_block(image, Some(target));
    }

    let mut off = image.code_start;
    while off + 2 <= image.code_end {
        if map.is_pool[off] {
            off += 2;
            continue;
        }
        let (insn, len) = image.decode_at(off);
        match insn {
            Insn::LdrLiteral { pool_addr, .. } => map.mark_pool(image, pool_addr),
            Insn::Branch { target } => {
                // Both the target and the fall-through instruction start with
                // fresh register state.
                map.mark_block(image, target);
                if off + len < image.code_end {
                    map.is_block[off + len] = true;
                }
            }
            Insn::BranchLink { target } => {
                // Mark the callee entry as a basic block; the instruction right
                // after `BL` keeps only those `r4..=r7` registers statically
                // proven preserved by `target` (unless another branch also joins
                // there, in which case that branch sets `is_block[off + len]`).
                map.mark_block(image, target);
            }
            Insn::BranchCond { target } => map.mark_block(image, target),
            _ => {}
        }
        off += len;
    }

    map
}

// ---------------------------------------------------------------------------
// Pass 2: forbidden constant scan (literal pools and non-code data)
// ---------------------------------------------------------------------------

/// Scan 4-byte-aligned literal-pool and non-code data words for forbidden
/// Option Byte addresses, unlock keys, and (in apps) restricted peripheral bases.
///
/// Non-pool instruction pairs are skipped so adjacent 16-bit opcodes cannot
/// accidentally spell a peripheral address (for example `movs r2, #8` `0x2208`
/// followed by `ands r2, r0` `0x4002`).
fn scan_forbidden_constants(
    policy: Policy,
    image: &Image<'_>,
    is_pool: &[bool],
) -> Result<(), AuditError> {
    let mut off = 0usize;
    while let Some(word) = image.read_u32_le(off) {
        let in_code = off >= image.code_start && off < image.code_end;
        if in_code && !is_pool[off] {
            off += 4;
            continue;
        }
        let addr = image.offset_to_addr(off);
        if (OPT_BYTES_BASE..OPT_BYTES_WORD_END).contains(&word) {
            return Err(AuditError::ForbiddenOptionBytesConstant { addr, value: word });
        }
        if word == FLASH_OPTKEYR {
            return Err(AuditError::ForbiddenOptKeyRegConstant { addr, value: word });
        }
        if (IOMUX_BASE..IOMUX_END).contains(&word) {
            return Err(AuditError::ForbiddenAppPeripheralConstant {
                peripheral: AppPeripheral::Iomux,
                addr,
                value: word,
            });
        }
        if word == STM32F4_OPT_KEY1 || word == STM32F4_OPT_KEY2 {
            return Err(AuditError::ForbiddenOptUnlockKeyConstant { addr, value: word });
        }
        if let Some(peripheral) = forbidden_peripheral_for_policy(policy, word) {
            return Err(AuditError::ForbiddenAppPeripheralConstant {
                peripheral,
                addr,
                value: word,
            });
        }
        off += 4;
    }
    Ok(())
}

const fn forbidden_peripheral_for_policy(policy: Policy, word: u32) -> Option<AppPeripheral> {
    match policy {
        Policy::Standalone => None,
        Policy::App => {
            if word >= SYSCFG_BASE && word < SYSCFG_END {
                Some(AppPeripheral::Syscfg)
            } else {
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pass 3: per-block abstract value tracking and MMIO store policy checks
// ---------------------------------------------------------------------------

/// Bit-level summary of a read-modify-write (RMW) value loaded from a
/// peripheral register and updated with bitwise `AND`/`BIC`/`ORR`.
///
/// Embedded code commonly edits a single pin by loading a 32-bit control
/// register, clearing/setting just that pin's bits, and writing it back.
/// Tracking `modified_bits` lets the verifier allow safe edits to unrelated
/// pins while rejecting edits that touch protected SWD or option-byte bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModifiedRegister {
    /// Register address the value was originally loaded from.
    source_addr: u32,
    /// Bits explicitly changed by `AND`/`BIC`/`ORR` (or helper mask args).
    modified_bits: u32,
    /// Bits guaranteed to be `1` when written back (for example after `ORR`).
    forced_ones: u32,
}

/// Abstract value tracked for one CPU register within a single basic block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum KnownValue {
    /// Runtime-dependent value (or unknown after a branch / call / stack load).
    #[default]
    Unknown,
    /// Exact 32-bit constant known at this point in the block.
    Constant(u32),
    /// Value loaded from an MMIO register and adjusted with bitwise ops.
    ModifiedRegister(ModifiedRegister),
}

impl KnownValue {
    const fn from_load(source_addr: u32) -> Self {
        Self::ModifiedRegister(ModifiedRegister {
            source_addr,
            modified_bits: 0,
            forced_ones: 0,
        })
    }

    const fn as_const(self) -> Option<u32> {
        match self {
            Self::Constant(v) => Some(v),
            Self::ModifiedRegister(_) | Self::Unknown => None,
        }
    }

    const fn and_mask(self, mask: u32) -> Self {
        match self {
            Self::Constant(v) => Self::Constant(v & mask),
            Self::ModifiedRegister(rmw) => Self::ModifiedRegister(ModifiedRegister {
                source_addr: rmw.source_addr,
                modified_bits: rmw.modified_bits | !mask,
                forced_ones: rmw.forced_ones & mask,
            }),
            Self::Unknown => Self::Unknown,
        }
    }

    const fn or_mask(self, bits: u32) -> Self {
        match self {
            Self::Constant(v) => Self::Constant(v | bits),
            Self::ModifiedRegister(rmw) => Self::ModifiedRegister(ModifiedRegister {
                source_addr: rmw.source_addr,
                modified_bits: rmw.modified_bits | bits,
                forced_ones: rmw.forced_ones | bits,
            }),
            Self::Unknown => Self::Unknown,
        }
    }
}

/// Current abstract values of all 16 Cortex-M0 registers (`r0..=r15`).
struct RegFile([KnownValue; 16]);

impl RegFile {
    const fn new() -> Self {
        Self([KnownValue::Unknown; 16])
    }

    const fn get(&self, reg: Reg) -> KnownValue {
        self.0[reg.index()]
    }

    const fn set(&mut self, reg: Reg, value: KnownValue) {
        self.0[reg.index()] = value;
    }

    fn clear_all(&mut self) {
        self.0.fill(KnownValue::Unknown);
    }

    /// Clear `r0..=r3` (arguments / return values clobbered by calls).
    fn clear_arg_regs(&mut self) {
        self.0[..4].fill(KnownValue::Unknown);
    }

    /// Clear every register except the subset of `r4..=r7` encoded in
    /// `preserved_mask` (bits `4..=7`).
    fn keep_only_callee_saved(&mut self, preserved_mask: u8) {
        let kept = preserved_mask & 0xf0;
        for (idx, slot) in self.0.iter_mut().enumerate() {
            if idx >= 8 || (kept & (1 << idx)) == 0 {
                *slot = KnownValue::Unknown;
            }
        }
    }

    fn clear_low(&mut self, regs: LowRegList) {
        for reg in regs.iter() {
            self.set(reg, KnownValue::Unknown);
        }
    }
}

fn eval_add_sub(lhs: KnownValue, rhs: KnownValue, sub: bool) -> KnownValue {
    match (lhs.as_const(), rhs.as_const()) {
        (Some(a), Some(b)) => KnownValue::Constant(if sub {
            a.wrapping_sub(b)
        } else {
            a.wrapping_add(b)
        }),
        _ => KnownValue::Unknown,
    }
}

fn eval_shift_imm(val: KnownValue, op: ShiftOp, imm: u32) -> KnownValue {
    val.as_const().map_or(KnownValue::Unknown, |v| {
        KnownValue::Constant(match op {
            ShiftOp::Lsl | ShiftOp::Lsr if imm >= 32 => 0,
            ShiftOp::Lsl => v.wrapping_shl(imm),
            ShiftOp::Lsr => v.wrapping_shr(imm),
            ShiftOp::Asr => v.cast_signed().wrapping_shr(imm.min(31)).cast_unsigned(),
        })
    })
}

fn eval_alu_reg(op: AluOp, a: KnownValue, b: KnownValue) -> KnownValue {
    match op {
        AluOp::And => b.as_const().map_or_else(
            || {
                a.as_const()
                    .map_or(KnownValue::Unknown, |mask| b.and_mask(mask))
            },
            |mask| a.and_mask(mask),
        ),
        AluOp::Eor => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => KnownValue::Constant(x ^ y),
            _ => KnownValue::Unknown,
        },
        AluOp::Lsl => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => {
                let shift = y & 0xff;
                KnownValue::Constant(if shift >= 32 { 0 } else { x << shift })
            }
            _ => KnownValue::Unknown,
        },
        AluOp::Lsr => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => {
                let shift = y & 0xff;
                KnownValue::Constant(if shift >= 32 { 0 } else { x >> shift })
            }
            _ => KnownValue::Unknown,
        },
        AluOp::Asr => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => {
                let shift = (y & 0xff).min(31);
                KnownValue::Constant(x.cast_signed().wrapping_shr(shift).cast_unsigned())
            }
            _ => KnownValue::Unknown,
        },
        AluOp::Rsb => b.as_const().map_or(KnownValue::Unknown, |y| {
            KnownValue::Constant(0u32.wrapping_sub(y))
        }),
        AluOp::Orr => b.as_const().map_or_else(
            || {
                a.as_const()
                    .map_or(KnownValue::Unknown, |mask| b.or_mask(mask))
            },
            |mask| a.or_mask(mask),
        ),
        AluOp::Mul => match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => KnownValue::Constant(x.wrapping_mul(y)),
            _ => KnownValue::Unknown,
        },
        AluOp::Bic => b
            .as_const()
            .map_or(KnownValue::Unknown, |mask| a.and_mask(!mask)),
        AluOp::Mvn => b
            .as_const()
            .map_or(KnownValue::Unknown, |y| KnownValue::Constant(!y)),
        // Flags-only instructions leave the destination register unchanged.
        AluOp::Tst | AluOp::Cmn => a,
        // Carry-dependent ops and rotates are conservatively treated as unknown.
        AluOp::Adc | AluOp::Sbc | AluOp::Ror => KnownValue::Unknown,
    }
}

fn eval_extend(op: ExtendOp, val: KnownValue) -> KnownValue {
    val.as_const().map_or(KnownValue::Unknown, |v| {
        let bytes = v.to_le_bytes();
        KnownValue::Constant(match op {
            ExtendOp::Sxth => {
                let lo = u16::from_le_bytes([bytes[0], bytes[1]]);
                i32::from(lo.cast_signed()).cast_unsigned()
            }
            ExtendOp::Sxtb => i32::from(bytes[0].cast_signed()).cast_unsigned(),
            ExtendOp::Uxth => v & 0xffff,
            ExtendOp::Uxtb => v & 0xff,
        })
    })
}

/// Interprocedural summary of a direct `BL` callee's effect on `r4..=r7` and
/// the caller's stack frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CalleeSummary {
    /// Subset of `r4..=r7` (bits `4..=7`) statically proven unchanged on every
    /// return path from this callee.
    preserved: u8,
    /// `true` iff every store executed by the callee is proven to target MMIO
    /// (`>= 0x4000_0000`) or strictly below its own entry `SP`, so it cannot
    /// tamper with a caller's saved `PUSH` frame.
    stack_safe: bool,
}

const MAX_CALLEE_INSNS: usize = 256;
const MAX_CALLEE_DEPTH: usize = 4;
const CALLEE_SAVED_MASK: u8 = 0xf0;

/// Statically prove which of `r4..=r7` a direct `BL` target preserves on every
/// reachable return path. Never trusts AAPCS blindly; fails closed to
/// [`CalleeSummary::default`] (`preserved = 0, stack_safe = false`) on any
/// unmodeled instruction, stack mismatch, indirect jump, or non-MMIO/non-local
/// store that could overwrite saved stack slots.
fn prove_callee_summary(
    image: &Image<'_>,
    map: &ImageMap,
    target_addr: u32,
    depth: usize,
    cache: &mut std::collections::HashMap<u32, CalleeSummary>,
) -> CalleeSummary {
    if let Some(&cached) = cache.get(&target_addr) {
        return cached;
    }
    if depth >= MAX_CALLEE_DEPTH {
        return CalleeSummary::default();
    }
    // Insert a conservative placeholder before recursing to break call cycles safely.
    cache.insert(target_addr, CalleeSummary::default());
    let summary = compute_callee_summary(image, map, target_addr, depth, cache);
    cache.insert(target_addr, summary);
    summary
}

fn compute_callee_summary(
    image: &Image<'_>,
    map: &ImageMap,
    target_addr: u32,
    depth: usize,
    cache: &mut std::collections::HashMap<u32, CalleeSummary>,
) -> CalleeSummary {
    let Some(entry_off) = image.code_addr_to_offset(target_addr) else {
        return CalleeSummary::default();
    };
    if map.is_pool[entry_off] {
        return CalleeSummary::default();
    }

    let (first_insn, first_len) = image.decode_at(entry_off);
    let (entry_push_regs, saved_mask, entry_push_lr, start_off) = match first_insn {
        Insn::Push {
            regs,
            push_lr: true,
        } => (
            regs,
            regs.bits() & CALLEE_SAVED_MASK,
            true,
            entry_off + first_len,
        ),
        _ => (LowRegList::from_u16(0), 0, false, entry_off),
    };

    let mut visited = std::collections::HashMap::<usize, u32>::new();
    let mut worklist = Vec::<(usize, u32, RegFile)>::new();
    worklist.push((start_off, 0, RegFile::new()));

    let mut written_mask: u8 = 0;
    let mut restored_mask: u8 = saved_mask;
    let mut stack_safe = true;
    let mut saw_return = false;

    while let Some((mut off, mut sp_delta, mut regs)) = worklist.pop() {
        loop {
            if off + 2 > image.code_end || map.is_pool[off] {
                return CalleeSummary::default();
            }
            if let Some(&prev_sp) = visited.get(&off) {
                if prev_sp != sp_delta {
                    return CalleeSummary::default();
                }
                break;
            }
            if visited.len() >= MAX_CALLEE_INSNS {
                return CalleeSummary::default();
            }
            visited.insert(off, sp_delta);

            let (insn, len) = image.decode_at(off);
            match insn {
                Insn::NoRegWrite => {}
                Insn::AddSubSpImm { imm, sub } => {
                    let next = if sub {
                        sp_delta.checked_add(imm)
                    } else {
                        sp_delta.checked_sub(imm)
                    };
                    let Some(next) = next else {
                        return CalleeSummary::default();
                    };
                    sp_delta = next;
                }
                Insn::StrSp { offset, .. } => {
                    if offset.checked_add(4).is_none_or(|end| end > sp_delta) {
                        stack_safe = false;
                    }
                }
                Insn::StrImm { rn, offset, .. } => {
                    let mmio = regs
                        .get(rn)
                        .as_const()
                        .and_then(|base| base.checked_add(offset))
                        .is_some_and(|addr| addr >= 0x4000_0000);
                    if !mmio {
                        stack_safe = false;
                    }
                }
                Insn::StrReg { rn, rm, .. } => {
                    let mmio = eval_add_sub(regs.get(rn), regs.get(rm), false)
                        .as_const()
                        .is_some_and(|addr| addr >= 0x4000_0000);
                    if !mmio {
                        stack_safe = false;
                    }
                }
                Insn::Stmia {
                    rn,
                    regs: store_regs,
                } => {
                    let mmio = regs
                        .get(rn)
                        .as_const()
                        .is_some_and(|addr| addr >= 0x4000_0000);
                    if !mmio {
                        stack_safe = false;
                    }
                    written_mask |= rn.callee_saved_bit();
                    let next = regs.get(rn).as_const().map_or(KnownValue::Unknown, |a| {
                        KnownValue::Constant(a.wrapping_add(store_regs.count() * 4))
                    });
                    regs.set(rn, next);
                }
                Insn::MovImm { rd, imm } => {
                    if rd == Reg::SP_REG || rd == Reg::PC_REG {
                        return CalleeSummary::default();
                    }
                    written_mask |= rd.callee_saved_bit();
                    regs.set(rd, KnownValue::Constant(imm));
                }
                Insn::AddSubImm { rd, rn, imm, sub } => {
                    if rd == Reg::SP_REG || rd == Reg::PC_REG {
                        return CalleeSummary::default();
                    }
                    written_mask |= rd.callee_saved_bit();
                    regs.set(
                        rd,
                        eval_add_sub(regs.get(rn), KnownValue::Constant(imm), sub),
                    );
                }
                Insn::AddSubReg { rd, rn, rm, sub } => {
                    if rd == Reg::SP_REG || rd == Reg::PC_REG {
                        return CalleeSummary::default();
                    }
                    written_mask |= rd.callee_saved_bit();
                    regs.set(rd, eval_add_sub(regs.get(rn), regs.get(rm), sub));
                }
                Insn::ShiftImm { op, rd, rm, imm } => {
                    written_mask |= rd.callee_saved_bit();
                    regs.set(rd, eval_shift_imm(regs.get(rm), op, imm));
                }
                Insn::AluReg { op, rd, rm } => {
                    if !matches!(op, AluOp::Tst | AluOp::Cmn) {
                        written_mask |= rd.callee_saved_bit();
                    }
                    regs.set(rd, eval_alu_reg(op, regs.get(rd), regs.get(rm)));
                }
                Insn::AddHigh { rd, rm } => {
                    if rd == Reg::SP_REG || rd == Reg::PC_REG {
                        return CalleeSummary::default();
                    }
                    written_mask |= rd.callee_saved_bit();
                    regs.set(rd, eval_add_sub(regs.get(rd), regs.get(rm), false));
                }
                Insn::MovHigh { rd, rm } => {
                    if rd == Reg::SP_REG || rd == Reg::PC_REG {
                        return CalleeSummary::default();
                    }
                    written_mask |= rd.callee_saved_bit();
                    regs.set(rd, regs.get(rm));
                }
                Insn::Extend { op, rd, rm } => {
                    written_mask |= rd.callee_saved_bit();
                    regs.set(rd, eval_extend(op, regs.get(rm)));
                }
                Insn::Adr { rd, addr } => {
                    written_mask |= rd.callee_saved_bit();
                    regs.set(rd, KnownValue::Constant(addr));
                }
                Insn::AddSpImm { rd } | Insn::LdrSp { rt: rd } => {
                    written_mask |= rd.callee_saved_bit();
                    regs.set(rd, KnownValue::Unknown);
                }
                Insn::LdrLiteral { rt, pool_addr } => {
                    written_mask |= rt.callee_saved_bit();
                    let value = image
                        .addr_to_offset(pool_addr, 4)
                        .and_then(|poff| image.read_u32_le(poff))
                        .map_or(KnownValue::Unknown, KnownValue::Constant);
                    regs.set(rt, value);
                }
                Insn::LdrReg { rt, .. } | Insn::LdrImm { rt, .. } => {
                    written_mask |= rt.callee_saved_bit();
                    regs.set(rt, KnownValue::Unknown);
                }
                Insn::Ldmia {
                    rn,
                    regs: load_regs,
                } => {
                    written_mask |= (load_regs.bits() & CALLEE_SAVED_MASK) | rn.callee_saved_bit();
                    step_ldmia(&mut regs, rn, load_regs);
                }
                Insn::Pop {
                    regs: pop_regs,
                    pop_pc: true,
                } => {
                    if !entry_push_lr || sp_delta != 0 || pop_regs != entry_push_regs {
                        return CalleeSummary::default();
                    }
                    let popped = pop_regs.bits() & CALLEE_SAVED_MASK;
                    // Any popped register is written from memory, so it only counts as
                    // preserved if it was saved at entry AND the stack frame stayed intact.
                    written_mask |= popped;
                    restored_mask &= popped;
                    saw_return = true;
                    break;
                }
                Insn::BranchExchange { rm, link: false }
                    if rm == Reg::LR && !entry_push_lr && sp_delta == 0 =>
                {
                    restored_mask = 0;
                    saw_return = true;
                    break;
                }
                Insn::BranchCond { target } => {
                    let Some(branch_off) = target.and_then(|a| image.code_addr_to_offset(a)) else {
                        return CalleeSummary::default();
                    };
                    worklist.push((branch_off, sp_delta, RegFile::new()));
                }
                Insn::Branch { target } => {
                    let Some(branch_off) = target.and_then(|a| image.code_addr_to_offset(a)) else {
                        return CalleeSummary::default();
                    };
                    off = branch_off;
                    regs.clear_all();
                    continue;
                }
                Insn::BranchLink { target } => {
                    let sub = target.map_or_else(CalleeSummary::default, |addr| {
                        prove_callee_summary(image, map, addr, depth + 1, cache)
                    });
                    written_mask |= CALLEE_SAVED_MASK & !sub.preserved;
                    stack_safe &= sub.stack_safe;
                    regs.keep_only_callee_saved(sub.preserved);
                }
                Insn::Push { .. }
                | Insn::Pop { pop_pc: false, .. }
                | Insn::BranchExchange { .. }
                | Insn::Other => return CalleeSummary::default(),
            }
            off += len;
        }
    }

    if !saw_return {
        return CalleeSummary::default();
    }
    let untouched = CALLEE_SAVED_MASK & !written_mask;
    let saved_and_restored = if stack_safe {
        saved_mask & restored_mask
    } else {
        0
    };
    CalleeSummary {
        preserved: untouched | saved_and_restored,
        stack_safe,
    }
}

/// Pass 3: walk each basic block tracking constants and RMW bitmasks,
/// rejecting any store or helper call that violates `policy`.
fn scan_thumb_blocks(policy: Policy, image: &Image<'_>, map: &ImageMap) -> Result<(), AuditError> {
    let mut regs = RegFile::new();
    let mut callee_cache = std::collections::HashMap::<u32, CalleeSummary>::new();
    let mut off = image.code_start;

    while off + 2 <= image.code_end {
        if map.is_pool[off] {
            regs.clear_all();
            off += 2;
            continue;
        }
        if map.is_block[off] {
            regs.clear_all();
        }
        let pc = image.offset_to_addr(off);
        let (insn, len) = image.decode_at(off);
        step_insn(policy, image, map, pc, insn, &mut regs, &mut callee_cache)?;
        off += len;
    }

    Ok(())
}

fn step_insn(
    policy: Policy,
    image: &Image<'_>,
    map: &ImageMap,
    pc: u32,
    insn: Insn,
    regs: &mut RegFile,
    callee_cache: &mut std::collections::HashMap<u32, CalleeSummary>,
) -> Result<(), AuditError> {
    match insn {
        Insn::MovImm { rd, imm } => regs.set(rd, KnownValue::Constant(imm)),
        Insn::AddSubImm { rd, rn, imm, sub } => {
            regs.set(
                rd,
                eval_add_sub(regs.get(rn), KnownValue::Constant(imm), sub),
            );
        }
        Insn::AddSubReg { rd, rn, rm, sub } => {
            regs.set(rd, eval_add_sub(regs.get(rn), regs.get(rm), sub));
        }
        Insn::ShiftImm { op, rd, rm, imm } => {
            regs.set(rd, eval_shift_imm(regs.get(rm), op, imm));
        }
        Insn::AluReg { op, rd, rm } => {
            regs.set(rd, eval_alu_reg(op, regs.get(rd), regs.get(rm)));
        }
        Insn::AddHigh { rd, rm } => {
            regs.set(rd, eval_add_sub(regs.get(rd), regs.get(rm), false));
        }
        Insn::MovHigh { rd, rm } => regs.set(rd, regs.get(rm)),
        Insn::Extend { op, rd, rm } => regs.set(rd, eval_extend(op, regs.get(rm))),
        Insn::Adr { rd, addr } => regs.set(rd, KnownValue::Constant(addr)),
        Insn::AddSpImm { rd } | Insn::LdrSp { rt: rd } => regs.set(rd, KnownValue::Unknown),
        Insn::StrSp { .. }
        | Insn::AddSubSpImm { .. }
        | Insn::Push { .. }
        | Insn::BranchCond { .. }
        | Insn::NoRegWrite
        | Insn::Other => {}
        Insn::LdrLiteral { rt, pool_addr } => {
            let value = image
                .addr_to_offset(pool_addr, 4)
                .and_then(|off| image.read_u32_le(off))
                .map_or(KnownValue::Unknown, KnownValue::Constant);
            regs.set(rt, value);
        }
        Insn::LdrReg { rt, rn, rm, .. } => {
            let value = eval_add_sub(regs.get(rn), regs.get(rm), false)
                .as_const()
                .map_or(KnownValue::Unknown, KnownValue::from_load);
            regs.set(rt, value);
        }
        Insn::StrReg { rt, rn, rm, width } => {
            if let Some(addr) = eval_add_sub(regs.get(rn), regs.get(rm), false).as_const() {
                check_store(policy, pc, addr, width.bytes(), regs.get(rt))?;
            }
        }
        Insn::LdrImm { rt, rn, offset, .. } => {
            let value = regs.get(rn).as_const().map_or(KnownValue::Unknown, |a| {
                KnownValue::from_load(a.wrapping_add(offset))
            });
            regs.set(rt, value);
        }
        Insn::StrImm {
            rt,
            rn,
            offset,
            width,
        } => {
            if let Some(addr) = regs.get(rn).as_const().map(|a| a.wrapping_add(offset)) {
                check_store(policy, pc, addr, width.bytes(), regs.get(rt))?;
            }
        }
        Insn::Pop {
            regs: pop_regs,
            pop_pc,
        } => {
            regs.clear_low(pop_regs);
            if pop_pc {
                regs.clear_all();
            }
        }
        Insn::Ldmia {
            rn,
            regs: load_regs,
        } => step_ldmia(regs, rn, load_regs),
        Insn::Stmia {
            rn,
            regs: store_regs,
        } => step_stmia(policy, pc, regs, rn, store_regs)?,
        Insn::BranchLink { target } => {
            check_helper_call(policy, pc, regs)?;
            let preserved = target.map_or(0, |addr| {
                prove_callee_summary(image, map, addr, 0, callee_cache).preserved
            });
            regs.keep_only_callee_saved(preserved);
        }
        Insn::BranchExchange { link: true, .. } => regs.clear_arg_regs(),
        Insn::BranchExchange { link: false, .. } | Insn::Branch { .. } => regs.clear_all(),
    }
    Ok(())
}

fn step_ldmia(regs: &mut RegFile, rn: Reg, load_regs: LowRegList) {
    regs.clear_low(load_regs);
    if !load_regs.contains(rn) {
        let next = regs.get(rn).as_const().map_or(KnownValue::Unknown, |a| {
            KnownValue::Constant(a.wrapping_add(load_regs.count() * 4))
        });
        regs.set(rn, next);
    }
}

fn step_stmia(
    policy: Policy,
    pc: u32,
    regs: &mut RegFile,
    rn: Reg,
    store_regs: LowRegList,
) -> Result<(), AuditError> {
    let mut cur = regs.get(rn).as_const();
    for reg in store_regs.iter() {
        if let Some(addr) = cur {
            check_store(policy, pc, addr, 4, regs.get(reg))?;
            cur = Some(addr.wrapping_add(4));
        }
    }
    regs.set(rn, cur.map_or(KnownValue::Unknown, KnownValue::Constant));
    Ok(())
}

/// Inspect common register-write helper conventions when `r0` holds a known
/// MMIO address:
/// - `write_reg(addr, value)` -> `r0 = addr, r1 = value`
/// - `update_field(addr, mask, value)` -> `r0 = addr, r1 = mask, r2 = value`
fn is_helper_mmio_addr(addr: u32) -> bool {
    let Some(end) = addr.checked_add(4) else {
        return false;
    };
    overlaps_u32(addr, end, OPT_BYTES_BASE, OPT_BYTES_END)
        || overlaps_u32(addr, end, 0x4000_0000, 0x6000_0000)
        || overlaps_u32(addr, end, 0xe000_0000, 0xe010_0000)
}

fn check_helper_call(policy: Policy, pc: u32, regs: &RegFile) -> Result<(), AuditError> {
    if let Some(addr) = regs.get(Reg::R0).as_const()
        && is_helper_mmio_addr(addr)
    {
        let val = match (regs.get(Reg::R1).as_const(), regs.get(Reg::R2).as_const()) {
            (Some(mask), Some(value)) => KnownValue::ModifiedRegister(ModifiedRegister {
                source_addr: addr,
                modified_bits: mask | value,
                forced_ones: value,
            }),
            (Some(value), None) => KnownValue::Constant(value),
            _ => KnownValue::Unknown,
        };
        check_store(policy, pc, addr, 4, val)?;
    }
    Ok(())
}

fn check_store(
    policy: Policy,
    pc: u32,
    addr: u32,
    width: u32,
    val: KnownValue,
) -> Result<(), AuditError> {
    let end = addr
        .checked_add(width)
        .ok_or(AuditError::StoreAddressOverflow { pc, addr, width })?;

    // Option Bytes, FLASH_OPTKEYR, and IOMUX are forbidden in every firmware image.
    if overlaps_u32(addr, end, OPT_BYTES_BASE, OPT_BYTES_END) {
        return Err(AuditError::ForbiddenOptionBytesWrite { pc, addr });
    }
    if overlaps_u32(addr, end, FLASH_OPTKEYR, FLASH_OPTKEYR + 4) {
        return Err(AuditError::ForbiddenOptKeyRegWrite { pc, addr });
    }
    if overlaps_u32(addr, end, IOMUX_BASE, IOMUX_END) {
        return Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::Iomux,
            pc,
            addr,
        });
    }

    // FLASH_CR policy:
    // - Standalone: forbid Option Byte control bits; allow main-flash programming.
    // - App: allow only known writes/RMWs restricted to CR_STRT | CR_LOCK
    //   (needed by data EEPROM); forbid PG, PER, Option Byte bits, and unknown writes.
    if overlaps_u32(addr, end, FLASH_CR, FLASH_CR + 4) {
        match policy {
            Policy::Standalone => {
                let offending_raw = match val {
                    KnownValue::Constant(v) => v,
                    KnownValue::ModifiedRegister(rmw) if rmw.source_addr == FLASH_CR => {
                        rmw.forced_ones
                    }
                    KnownValue::ModifiedRegister(_) | KnownValue::Unknown => {
                        return Err(AuditError::ForbiddenFlashCrOptionBits {
                            pc,
                            bits: FlashCrOptionBits::all(),
                        });
                    }
                };
                let bits = FlashCrOptionBits::from_bits_truncate(offending_raw);
                if !bits.is_empty() {
                    return Err(AuditError::ForbiddenFlashCrOptionBits { pc, bits });
                }
            }
            Policy::App => match val {
                KnownValue::Constant(v) => {
                    let bits = FlashCrOptionBits::from_bits_truncate(v);
                    if !bits.is_empty() {
                        return Err(AuditError::ForbiddenFlashCrOptionBits { pc, bits });
                    }
                    if (v & !APP_ALLOWED_FLASH_CR_BITS) != 0 {
                        return Err(AuditError::ForbiddenAppFlashCrWrite { pc, addr });
                    }
                }
                KnownValue::ModifiedRegister(rmw) => {
                    let bits = FlashCrOptionBits::from_bits_truncate(rmw.forced_ones);
                    if !bits.is_empty() {
                        return Err(AuditError::ForbiddenFlashCrOptionBits { pc, bits });
                    }
                    if rmw.source_addr != FLASH_CR
                        || (rmw.modified_bits & !APP_ALLOWED_FLASH_CR_BITS) != 0
                    {
                        return Err(AuditError::ForbiddenAppFlashCrWrite { pc, addr });
                    }
                }
                KnownValue::Unknown => {
                    return Err(AuditError::ForbiddenAppFlashCrWrite { pc, addr });
                }
            },
        }
    }

    match policy {
        Policy::Standalone => check_standalone_gpio_store(pc, addr, end, val),
        Policy::App => check_app_store(pc, addr, end, val),
    }
}

fn check_app_store(pc: u32, addr: u32, end: u32, val: KnownValue) -> Result<(), AuditError> {
    check_standalone_gpio_store(pc, addr, end, val)?;
    if overlaps_u32(addr, end, FLASH_CTRL_BASE, FLASH_CTRL_END) {
        let allowed_reg = addr == FLASH_KEYR
            || addr == FLASH_SR
            || addr == FLASH_CR
            || addr == FLASH_AR
            || addr == FLASH_ECR;
        if !allowed_reg || end != addr + 4 {
            return Err(AuditError::ForbiddenAppPeripheralWrite {
                peripheral: AppPeripheral::FlashCtrl,
                pc,
                addr,
            });
        }
    }
    if overlaps_u32(addr, end, FLASH_ECR, FLASH_ECR + 4) {
        let disallowed = match val {
            KnownValue::Constant(v) => (v & !APP_ALLOWED_FLASH_ECR_BITS) != 0,
            KnownValue::ModifiedRegister(rmw) => {
                rmw.source_addr != FLASH_ECR
                    || (rmw.modified_bits & !APP_ALLOWED_FLASH_ECR_BITS) != 0
            }
            KnownValue::Unknown => true,
        };
        if disallowed {
            return Err(AuditError::ForbiddenAppPeripheralWrite {
                peripheral: AppPeripheral::FlashCtrl,
                pc,
                addr,
            });
        }
    }
    if overlaps_u32(addr, end, RCC_BASE, RCC_END)
        && ((addr != RCC_AHBENR && addr != RCC_APB2ENR) || end != addr + 4)
    {
        return Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::Rcc,
            pc,
            addr,
        });
    }
    if overlaps_u32(addr, end, SYSCFG_BASE, SYSCFG_END) {
        return Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::Syscfg,
            pc,
            addr,
        });
    }
    if overlaps_u32(addr, end, IWDG_BASE, IWDG_END)
        && (addr != IWDG_KR || val != KnownValue::Constant(IWDG_KEY_RELOAD))
    {
        return Err(AuditError::ForbiddenAppIwdgWrite { pc, addr });
    }
    if overlaps_u32(addr, end, GPIO_BASE, GPIO_END) {
        let gpio = GpioAddress::from_addr(addr);
        if gpio.register.is_some_and(GpioRegister::is_configuration) {
            return Err(AuditError::ForbiddenAppGpioConfigWrite { pc, addr });
        }
        if gpio.port == Some(GpioPort::C) {
            match gpio.register {
                Some(GpioRegister::Odr) => {
                    return Err(AuditError::ForbiddenAppGpiocOdrWrite { pc, addr });
                }
                Some(GpioRegister::Bsrr) => match val {
                    KnownValue::Constant(v) if (v & CHARGER_ENABLE_PIN.bit()) == 0 => {}
                    _ => return Err(AuditError::ForbiddenAppGpiocBsrrWrite { pc, addr }),
                },
                _ => {}
            }
        }
    }
    Ok(())
}

/// Protected SWD debug pins on one GPIO port for [`Policy::Standalone`].
struct ProtectedSwdPins {
    label: &'static str,
    mode_mask: u32,
    mode_alternate_function: u32,
    output_type_mask: u32,
    afr_register: GpioRegister,
    afr_mask: u32,
}

const HK32_PB5_SWCLK: ProtectedSwdPins = ProtectedSwdPins {
    label: "PB5 (SWCLK)",
    mode_mask: HK32_SWD_MOD_MASK,
    mode_alternate_function: HK32_SWD_MODER_AF,
    output_type_mask: HK32_SWD_OTYPE_MASK,
    afr_register: GpioRegister::AfrL,
    afr_mask: HK32_SWD_AFRL_MASK,
};

const HK32_PD5_SWDIO: ProtectedSwdPins = ProtectedSwdPins {
    label: "PD5 (SWDIO)",
    mode_mask: HK32_SWD_MOD_MASK,
    mode_alternate_function: HK32_SWD_MODER_AF,
    output_type_mask: HK32_SWD_OTYPE_MASK,
    afr_register: GpioRegister::AfrL,
    afr_mask: HK32_SWD_AFRL_MASK,
};

const STM32_PA13_PA14_SWD: ProtectedSwdPins = ProtectedSwdPins {
    label: "PA13/PA14 (SWD)",
    mode_mask: SWD_MOD_MASK,
    mode_alternate_function: SWD_MODER_AF,
    output_type_mask: SWD_OTYPE_MASK,
    afr_register: GpioRegister::AfrH,
    afr_mask: SWD_AFRH_MASK,
};

fn check_standalone_gpio_store(
    pc: u32,
    addr: u32,
    end: u32,
    val: KnownValue,
) -> Result<(), AuditError> {
    if !overlaps_u32(addr, end, GPIO_BASE, GPIO_END) {
        return Ok(());
    }
    let gpio = GpioAddress::from_addr(addr);
    let (Some(port), Some(register)) = (gpio.port, gpio.register) else {
        return Ok(());
    };
    let pins = match port {
        GpioPort::A => &STM32_PA13_PA14_SWD,
        GpioPort::B => &HK32_PB5_SWCLK,
        GpioPort::D => &HK32_PD5_SWDIO,
        GpioPort::C => return Ok(()),
    };
    check_swd_register(pc, addr, register, val, pins)
}

/// Ensure a write to one GPIO configuration register keeps `pins` in their
/// default SWD alternate-function state (`expected` under `mask`).
fn check_swd_register(
    pc: u32,
    addr: u32,
    register: GpioRegister,
    val: KnownValue,
    pins: &ProtectedSwdPins,
) -> Result<(), AuditError> {
    let (mask, expected) = match register {
        GpioRegister::Moder => (pins.mode_mask, pins.mode_alternate_function),
        GpioRegister::Ospeedr | GpioRegister::Pupdr => (pins.mode_mask, 0),
        GpioRegister::Otyper => (pins.output_type_mask, 0),
        reg if reg == pins.afr_register => (pins.afr_mask, 0),
        _ => return Ok(()),
    };

    match val {
        KnownValue::Constant(value) if (value & mask) != expected => {
            Err(AuditError::ForbiddenSwdWrite {
                pc,
                pin_name: pins.label,
                register,
                value,
            })
        }
        KnownValue::ModifiedRegister(rmw)
            if rmw.source_addr == addr && (rmw.modified_bits & mask) != 0 =>
        {
            Err(AuditError::ForbiddenSwdReadModifyWrite {
                pc,
                pin_name: pins.label,
                register,
            })
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;
