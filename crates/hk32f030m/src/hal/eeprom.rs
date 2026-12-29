//! Bounded byte access to the HK32F030MF4P6 data EEPROM (`0x0C00_0000..0x0C00_01C0`).

use super::mmio::{addr_to_usize, read, write};
use crate::memory::{EEPROM_SIZE, EEPROM_START};
use crate::regs::{FLASH_CR_FORBIDDEN_MASK, FLASH_CTRL_BASE, flash};

const CR_ADDR: u32 = FLASH_CTRL_BASE + flash::CR;
const SR_ADDR: u32 = FLASH_CTRL_BASE + flash::SR;
const KEY_ADDR: u32 = FLASH_CTRL_BASE + flash::KEYR;
const AR_ADDR: u32 = FLASH_CTRL_BASE + flash::AR;
const ECR_ADDR: u32 = FLASH_CTRL_BASE + flash::ECR;
const FLASH_TIMEOUT: u32 = 1_000_000;

#[inline]
unsafe fn set_bits(addr: u32, bits: u32) {
    // SAFETY: caller ensures `addr` is a valid RMW control register and `bits` are permitted.
    unsafe { write(addr, read(addr) | bits) };
}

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

    fn addresses(self) -> impl Iterator<Item = u32> {
        let mut next = self.start;
        (0..self.len).map(move |_| {
            let current = next;
            next += 1;
            current
        })
    }
}

fn wait_ready() -> Result<(), EepromError> {
    let mut remaining = FLASH_TIMEOUT;
    // SAFETY: FLASH_SR is a readable status register.
    while unsafe { read(SR_ADDR) } & flash::SR_BSY != 0 {
        if remaining == 0 {
            return Err(EepromError::FlashError);
        }
        remaining -= 1;
        cortex_m::asm::nop();
    }
    // SAFETY: FLASH_SR is a readable status register.
    let status = unsafe { read(SR_ADDR) };
    if status & flash::SR_ERR_MASK != 0 {
        // SAFETY: writing ones clears the reported status flags.
        unsafe { write(SR_ADDR, flash::SR_ERR_MASK) };
        return Err(EepromError::FlashError);
    }
    Ok(())
}

/// Zero-sized typestate proof that the flash controller is unlocked for data
/// EEPROM operations with no Option Byte control bits active.
///
/// Dropping this handle unconditionally clears `FLASH_ECR` and relocks `FLASH_CR`.
struct UnlockedEepromFlash {
    _private: (),
}

const _: () = assert!(core::mem::size_of::<UnlockedEepromFlash>() == 0);

impl UnlockedEepromFlash {
    fn unlock() -> Result<Self, EepromError> {
        wait_ready()?;
        // SAFETY: FLASH_CR is a readable controller register.
        let cr = unsafe { read(CR_ADDR) };
        if cr & FLASH_CR_FORBIDDEN_MASK != 0 {
            return Err(EepromError::ForbiddenControlBits);
        }
        // Clear sticky status flags before unlocking (matches main-flash `.ramcode`).
        // SAFETY: writing ones to FLASH_SR clears WRPRTERR | EOP.
        unsafe { write(SR_ADDR, flash::SR_CLEAR_ALL) };
        if cr & flash::CR_LOCK != 0 {
            // SAFETY: these unlock the main flash controller; OPTKEYR is untouched.
            unsafe {
                write(KEY_ADDR, flash::KEY1);
                write(KEY_ADDR, flash::KEY2);
            }
        }
        // SAFETY: FLASH_CR is readable after unlock.
        if unsafe { read(CR_ADDR) } & flash::CR_UNSAFE_AFTER_UNLOCK != 0 {
            // SAFETY: relock the controller on abnormal state.
            unsafe { set_bits(CR_ADDR, flash::CR_LOCK) };
            return Err(EepromError::ForbiddenControlBits);
        }
        let unlocked = Self { _private: () };
        wait_ready()?;
        Ok(unlocked)
    }

    #[expect(
        clippy::unused_self,
        reason = "typestate token proves flash is unlocked for data EEPROM"
    )]
    fn program_byte(&self, address: u32, byte: u8) -> Result<(), EepromError> {
        let ptr = core::ptr::without_provenance_mut::<u8>(addr_to_usize(address));
        // Skip erase/program cycles for unchanged bytes to minimize wear and flash stall.
        // SAFETY: caller supplies an address from a validated `EepromRange`.
        if unsafe { ptr.read_volatile() } == byte {
            return Ok(());
        }
        // Vendor EEPROM_EraseByte sequence: set EEPROM_ER, load AR, set STRT, wait, clear ECR.
        wait_ready()?;
        // SAFETY: address is in validated data EEPROM; control writes avoid Option Bytes.
        unsafe {
            write(ECR_ADDR, flash::ECR_EEPROM_ER);
            write(AR_ADDR, address);
            set_bits(CR_ADDR, flash::CR_STRT);
        }
        let erased = wait_ready();
        // SAFETY: clear all EEPROM operation mode bits.
        unsafe { write(ECR_ADDR, 0) };
        erased?;

        // Vendor EEPROM_ProgramByte sequence: set EEPROM_BPG, write byte, wait, clear ECR, verify.
        wait_ready()?;
        // SAFETY: enable EEPROM byte programming mode only (never main-flash BPG).
        unsafe {
            write(ECR_ADDR, flash::ECR_EEPROM_BPG);
            ptr.write_volatile(byte);
        }
        let programmed = wait_ready();
        // SAFETY: clear all EEPROM operation mode bits.
        unsafe { write(ECR_ADDR, 0) };
        programmed?;

        // SAFETY: read back programmed byte to detect silent write failure.
        if unsafe { ptr.read_volatile() } != byte {
            return Err(EepromError::FlashError);
        }
        Ok(())
    }
}

impl Drop for UnlockedEepromFlash {
    fn drop(&mut self) {
        // SAFETY: always leave EEPROM operation bits cleared and controller locked.
        unsafe {
            write(ECR_ADDR, 0);
            set_bits(CR_ADDR, flash::CR_LOCK);
        }
    }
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
    for (address, dst) in range.addresses().zip(out.iter_mut()) {
        let ptr = core::ptr::without_provenance::<u8>(addr_to_usize(address));
        // SAFETY: `range` proves every address lies inside data EEPROM.
        *dst = unsafe { ptr.read_volatile() };
    }
    Ok(())
}

/// Erase and program a validated byte range in EEPROM.
///
/// Uses only `FLASH_KEYR` and EEPROM-specific `FLASH_ECR` modes; Option Bytes
/// (`0x1FFF_F800..0x1FFF_F818`), `FLASH_OPTKEYR`, and forbidden Option Byte
/// control bits are never touched.
///
/// # Errors
///
/// Returns [`EepromError::OutOfBounds`] for an invalid interval,
/// [`EepromError::FlashError`] for controller failure, or
/// [`EepromError::ForbiddenControlBits`] if forbidden control bits are set.
#[inline(never)]
pub fn write_bytes(offset: u16, data: &[u8]) -> Result<(), EepromError> {
    let range = EepromRange::try_new(offset, data.len())?;
    if data.is_empty() {
        return Ok(());
    }
    let flash = UnlockedEepromFlash::unlock()?;
    for (address, &byte) in range.addresses().zip(data.iter()) {
        flash.program_byte(address, byte)?;
    }
    Ok(())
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
