//! Bounded byte access to the HK32F030MF4P6 data EEPROM.

use super::mmio::{addr_to_usize, read, write};
use crate::memory::{EEPROM_END, EEPROM_START};
use crate::regs::{FLASH_CR_FORBIDDEN_MASK, FLASH_CTRL_BASE, flash};

#[inline]
unsafe fn set_bits(addr: u32, bits: u32) {
    // SAFETY: caller ensures `addr` is a valid RMW control register and `bits` are permitted.
    unsafe { write(addr, read(addr) | bits) };
}

/// HK32F030MF4P6 data EEPROM capacity in bytes.
#[cfg(target_pointer_width = "32")]
pub const EEPROM_SIZE: usize = usize::from_le_bytes((EEPROM_END - EEPROM_START).to_le_bytes());
/// HK32F030MF4P6 data EEPROM capacity in bytes.
#[cfg(target_pointer_width = "64")]
pub const EEPROM_SIZE: usize = {
    let [b0, b1, b2, b3] = (EEPROM_END - EEPROM_START).to_le_bytes();
    usize::from_le_bytes([b0, b1, b2, b3, 0, 0, 0, 0])
};

const FLASH_TIMEOUT: u32 = 1_000_000;

/// Failure returned by a bounded EEPROM operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EepromError {
    /// The requested byte range exceeds the data EEPROM.
    OutOfBounds,
    /// The flash controller reported an error or did not become ready.
    FlashError,
    /// A forbidden flash control bit was already set; the request was refused.
    ForbiddenControlBits,
}

/// A byte interval validated to lie entirely in data EEPROM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EepromRange {
    start: u32,
    len: usize,
}

impl EepromRange {
    /// Validate `offset..offset + len` against the data EEPROM bounds.
    ///
    /// # Errors
    ///
    /// Returns [`EepromError::OutOfBounds`] if the interval extends past EEPROM.
    pub fn try_new(offset: u16, len: usize) -> Result<Self, EepromError> {
        let start = usize::from(offset);
        if start > EEPROM_SIZE || len > EEPROM_SIZE - start {
            return Err(EepromError::OutOfBounds);
        }
        Ok(Self {
            start: EEPROM_START + u32::from(offset),
            len,
        })
    }

    fn start_address(self) -> u32 {
        self.start
    }

    fn len(self) -> usize {
        self.len
    }
}

fn wait_ready() -> Result<(), EepromError> {
    let mut remaining = FLASH_TIMEOUT;
    // SAFETY: FLASH_SR is a readable status register.
    while unsafe { read(FLASH_CTRL_BASE + flash::SR) } & flash::SR_BSY != 0 {
        if remaining == 0 {
            return Err(EepromError::FlashError);
        }
        remaining -= 1;
        cortex_m::asm::nop();
    }
    // SAFETY: FLASH_SR is a readable status register.
    let status = unsafe { read(FLASH_CTRL_BASE + flash::SR) };
    if status & flash::SR_ERR_MASK != 0 {
        // SAFETY: writing ones clears the reported status flags.
        unsafe { write(FLASH_CTRL_BASE + flash::SR, flash::SR_ERR_MASK) };
        return Err(EepromError::FlashError);
    }
    Ok(())
}

/// Read a validated byte range from EEPROM.
///
/// Empty ranges at the exclusive EEPROM end are valid. The permitted physical
/// byte addresses are `EEPROM_START..EEPROM_END`; Option Bytes are not accessed.
///
/// # Errors
///
/// Returns [`EepromError::OutOfBounds`] if the requested interval is invalid.
pub fn read_bytes(offset: u16, out: &mut [u8]) -> Result<(), EepromError> {
    let range = EepromRange::try_new(offset, out.len())?;
    let mut address = range.start_address();
    let mut index = 0;
    while index < range.len() {
        let ptr = core::ptr::without_provenance::<u8>(addr_to_usize(address));
        // SAFETY: the range proof keeps each volatile read inside data EEPROM.
        out[index] = unsafe { ptr.read_volatile() };
        address += 1;
        index += 1;
    }
    Ok(())
}

/// Erase and program a validated byte range in EEPROM.
///
/// This routine uses only `FLASH_KEYR` and EEPROM-specific `FLASH_ECR` modes.
/// The Option Bytes (`0x1FFF_F800..0x1FFF_F818`), `FLASH_OPTKEYR`, and forbidden
/// Option Byte control bits are never touched.
///
/// # Errors
///
/// Returns [`EepromError::OutOfBounds`] for an invalid interval,
/// [`EepromError::FlashError`] for controller failure, or
/// [`EepromError::ForbiddenControlBits`] if forbidden control bits are set.
#[inline(never)]
pub fn write_bytes(offset: u16, data: &[u8]) -> Result<(), EepromError> {
    let range = EepromRange::try_new(offset, data.len())?;
    if range.len() == 0 {
        return Ok(());
    }
    let cr_addr = FLASH_CTRL_BASE + flash::CR;
    let sr_addr = FLASH_CTRL_BASE + flash::SR;
    let key_addr = FLASH_CTRL_BASE + flash::KEYR;
    let ecr_addr = FLASH_CTRL_BASE + flash::ECR;
    wait_ready()?;

    // SAFETY: FLASH_CR is a readable controller register.
    let cr = unsafe { read(cr_addr) };
    // Refuse operation if any Option Byte control bit is already set.
    if cr & FLASH_CR_FORBIDDEN_MASK != 0 {
        return Err(EepromError::ForbiddenControlBits);
    }
    // Clear sticky status flags before unlocking (matches main-flash `.ramcode`).
    // SAFETY: writing ones to FLASH_SR clears WRPRTERR | EOP.
    unsafe { write(sr_addr, flash::SR_CLEAR_ALL) };
    if cr & flash::CR_LOCK != 0 {
        // SAFETY: these unlock the main flash controller; OPTKEYR is untouched.
        unsafe {
            write(key_addr, flash::KEY1);
            write(key_addr, flash::KEY2);
        }
    }
    // Verify unlock succeeded and no forbidden Option Byte control bit is set.
    // SAFETY: FLASH_CR is readable after unlock.
    if unsafe { read(cr_addr) } & flash::CR_UNSAFE_AFTER_UNLOCK != 0 {
        // SAFETY: relock the controller on abnormal state.
        unsafe { set_bits(cr_addr, flash::CR_LOCK) };
        return Err(EepromError::ForbiddenControlBits);
    }
    let result = (|| {
        wait_ready()?;
        let mut address = range.start_address();
        let mut index = 0;
        while index < range.len() {
            let ptr = core::ptr::without_provenance_mut::<u8>(addr_to_usize(address));
            // Skip erase/program cycles for unchanged bytes to minimize wear and flash stall.
            // SAFETY: range proof keeps reads inside data EEPROM.
            if unsafe { ptr.read_volatile() } == data[index] {
                address += 1;
                index += 1;
                continue;
            }
            // Vendor EEPROM_EraseByte sequence: set EEPROM_ER (exact constant, never BPG),
            // load AR, set STRT, wait for completion, then clear FLASH_ECR.
            wait_ready()?;
            // SAFETY: address is in validated data EEPROM; control writes avoid Option Bytes.
            unsafe {
                write(ecr_addr, flash::ECR_EEPROM_ER);
                write(FLASH_CTRL_BASE + flash::AR, address);
                set_bits(cr_addr, flash::CR_STRT);
            }
            let erased = wait_ready();
            // SAFETY: clear all EEPROM operation mode bits.
            unsafe { write(ecr_addr, 0) };
            erased?;

            // Vendor EEPROM_ProgramByte sequence: set EEPROM_BPG and perform one
            // volatile byte store, then wait, clear FLASH_ECR, and verify readback.
            wait_ready()?;
            // SAFETY: enable EEPROM byte programming mode only (never main-flash BPG).
            unsafe { write(ecr_addr, flash::ECR_EEPROM_BPG) };
            // SAFETY: range proof keeps this byte store inside EEPROM and EEPROM_BPG is enabled.
            unsafe { ptr.write_volatile(data[index]) };
            let programmed = wait_ready();
            // SAFETY: clear all EEPROM operation mode bits.
            unsafe { write(ecr_addr, 0) };
            programmed?;

            // SAFETY: read back programmed byte to detect silent write failure.
            if unsafe { ptr.read_volatile() } != data[index] {
                return Err(EepromError::FlashError);
            }

            address += 1;
            index += 1;
        }
        Ok(())
    })();
    // Ensure EEPROM operation-mode bits remain disabled and relock the controller.
    unsafe {
        write(ecr_addr, 0);
        set_bits(cr_addr, flash::CR_LOCK);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{EEPROM_SIZE, EepromError, EepromRange};

    #[test]
    fn validates_complete_eeprom_ranges() {
        assert!(EepromRange::try_new(0, EEPROM_SIZE).is_ok());
        let end_offset = u16::try_from(EEPROM_SIZE).unwrap();
        assert!(EepromRange::try_new(end_offset, 0).is_ok());
        assert_eq!(
            EepromRange::try_new(end_offset, 1),
            Err(EepromError::OutOfBounds)
        );
        assert_eq!(
            EepromRange::try_new(0, EEPROM_SIZE + 1),
            Err(EepromError::OutOfBounds)
        );
        assert_eq!(
            EepromRange::try_new(u16::MAX, 1),
            Err(EepromError::OutOfBounds)
        );
    }
}
