//! HK32F030MF4P6 memory map and coarse address-range classifier.

#![forbid(unsafe_code)]

use core::fmt;

/// Start address of HK32F030MF4P6 main flash (`0x0800_0000`).
pub const FLASH_BASE: u32 = 0x0800_0000;
const FLASH_SIZE_U32: u32 = 16_384;
/// Total HK32F030MF4P6 main flash size (16 KiB).
pub const FLASH_SIZE: usize = FLASH_SIZE_U32 as usize;
/// Exclusive end address of the 16 KiB main flash (`0x0800_4000`).
pub const FLASH_END: u32 = FLASH_BASE + FLASH_SIZE_U32;
/// Size of one HK32F030M flash erase/program page (128 bytes).
pub const PAGE_SIZE: usize = 128;

/// Start of on-chip 2 KiB SRAM (`0x2000_0000`).
pub const SRAM_BASE: u32 = 0x2000_0000;
/// Exclusive end of on-chip SRAM and default initial stack pointer (`0x2000_0800`).
pub const SRAM_END: u32 = 0x2000_0800;
/// Initial main stack pointer at the top of the 2 KiB HK32F030M SRAM.
pub const INITIAL_MSP: u32 = SRAM_END;
/// Length in bytes of the Cortex-M0 vector table (48 words).
pub const VECTORS_LEN: usize = 192;

/// Start of on-chip EEPROM (`0x0C00_0000`).
pub const EEPROM_START: u32 = 0x0c00_0000;
/// Exclusive end of on-chip EEPROM (`0x0C00_01C0`).
pub const EEPROM_END: u32 = 0x0c00_01c0;
/// Start of factory bootloader ROM (`0x1FFF_E000`).
pub const SYSTEM_MEM_START: u32 = 0x1fff_e000;
/// Exclusive end of System Memory (`0x2000_0000`).
pub const SYSTEM_MEM_END: u32 = 0x2000_0000;

/// Start of the HK32 Option Bytes block (`0x1FFF_F800`).
///
/// Option Bytes store chip-wide non-volatile settings including readout
/// protection (`RDP`). Writing `RDP2` (`0x33CC`) permanently disables SWD
/// debugging and cannot be undone.
pub const OPT_BYTES_BASE: u32 = 0x1fff_f800;
/// Exclusive end of the 6 Option Byte words (`OB0..=OB5`).
///
/// Factory calibration data (such as HSI clock trim at `0x1FFF_F820`) lives
/// immediately after this address, so standalone firmware is allowed to read
/// constants past `OPT_BYTES_WORD_END`.
pub const OPT_BYTES_WORD_END: u32 = 0x1fff_f818;
/// Exclusive end of the Option Bytes region rejected for writes (`0x2000_0000`).
pub const OPT_BYTES_END: u32 = 0x2000_0000;
/// Factory HSI32 oscillator trim calibration word (`0x1FFF_F820`).
pub const HSI_TRIM_ADDR: u32 = 0x1fff_f820;

/// Start of memory-mapped peripheral register space (`0x4000_0000`).
pub const PERIPH_START: u32 = 0x4000_0000;

/// Half-open interval overlap check for `u32` address ranges.
#[inline]
#[must_use]
pub const fn overlaps_u32(a_start: u32, a_end: u32, b_start: u32, b_end: u32) -> bool {
    a_start < b_end && a_end > b_start
}

/// Half-open interval overlap check for `u64` address ranges.
#[inline]
#[must_use]
pub const fn overlaps_u64(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> bool {
    a_start < b_end && a_end > b_start
}

/// Coarse region classification for `HK32F030MF4P6` address ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryArea {
    /// Ordinary 16 KiB main flash (`0x0800_0000..0x0800_4000`).
    MainFlash,
    /// Option Bytes (`0x1FFF_F800..0x1FFF_F818`). Checked before `SystemMemory`.
    OptionBytes,
    /// Factory bootloader ROM (`0x1FFF_E000..0x2000_0000`, excluding Option Bytes).
    SystemMemory,
    /// On-chip EEPROM (`0x0C00_0000..0x0C00_01C0`).
    Eeprom,
    /// Memory-mapped peripheral register space (`>= 0x4000_0000`).
    Peripherals,
    /// Any other address range outside ordinary main flash (including SRAM).
    OutsideFlash,
}

impl MemoryArea {
    /// Plain-English description with address bounds for diagnostics.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::MainFlash => "HK32 main flash (0x08000000..0x08004000)",
            Self::OptionBytes => "HK32 Option Bytes (0x1ffff800..0x1ffff818)",
            Self::SystemMemory => "System Memory (0x1fffe000..0x20000000)",
            Self::Eeprom => "EEPROM (0x0c000000..0x0c0001c0)",
            Self::Peripherals => "peripheral space (>= 0x40000000)",
            Self::OutsideFlash => "outside HK32 main flash (0x08000000..0x08004000)",
        }
    }
}

impl fmt::Display for MemoryArea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.description())
    }
}

/// Classify a half-open `start..end` address range against the `HK32F030MF4P6` memory map.
#[must_use]
pub const fn classify_range(start: u64, end: u64) -> MemoryArea {
    if overlaps_u64(start, end, OPT_BYTES_BASE as u64, OPT_BYTES_WORD_END as u64) {
        return MemoryArea::OptionBytes;
    }
    if overlaps_u64(start, end, SYSTEM_MEM_START as u64, SYSTEM_MEM_END as u64) {
        return MemoryArea::SystemMemory;
    }
    if overlaps_u64(start, end, EEPROM_START as u64, EEPROM_END as u64) {
        return MemoryArea::Eeprom;
    }
    if end > PERIPH_START as u64 {
        return MemoryArea::Peripherals;
    }
    if start >= FLASH_BASE as u64 && end <= FLASH_END as u64 {
        return MemoryArea::MainFlash;
    }
    MemoryArea::OutsideFlash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_range_enforces_option_bytes_precedence_and_bounds() {
        assert_eq!(
            classify_range(u64::from(FLASH_BASE), u64::from(FLASH_END)),
            MemoryArea::MainFlash
        );
        assert_eq!(
            classify_range(u64::from(OPT_BYTES_BASE), u64::from(OPT_BYTES_WORD_END)),
            MemoryArea::OptionBytes
        );
        // Factory calibration immediately after OB5 is SystemMemory, not OptionBytes.
        assert_eq!(
            classify_range(u64::from(HSI_TRIM_ADDR), u64::from(HSI_TRIM_ADDR + 4)),
            MemoryArea::SystemMemory
        );
        assert_eq!(
            classify_range(u64::from(EEPROM_START), u64::from(EEPROM_END)),
            MemoryArea::Eeprom
        );
        assert_eq!(
            classify_range(u64::from(PERIPH_START), u64::from(PERIPH_START + 4)),
            MemoryArea::Peripherals
        );
        assert_eq!(
            classify_range(u64::from(SRAM_BASE), u64::from(SRAM_END)),
            MemoryArea::OutsideFlash
        );
    }

    #[test]
    fn half_open_overlaps_treat_touching_endpoints_as_disjoint() {
        assert!(!overlaps_u32(0, 4, 4, 8));
        assert!(overlaps_u32(0, 5, 4, 8));
        assert!(!overlaps_u64(0, 4, 4, 8));
        assert!(overlaps_u64(3, 5, 4, 8));
    }
}
