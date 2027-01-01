//! Byte programming for the HK32 data EEPROM. The app owns the controller
//! with interrupts masked. Main flash programming runs separately from SRAM.

use super::mmio::{addr_to_usize, read, write};
use crate::{
    EEPROM_START, EepromRegion,
    regs::{FLASH_CR, FLASH_CR_FORBIDDEN_MASK, FLASH_CTRL_BASE, flash},
};

const SR_ADDR: u32 = FLASH_CTRL_BASE + flash::SR;
const KEY_ADDR: u32 = FLASH_CTRL_BASE + flash::KEYR;
const AR_ADDR: u32 = FLASH_CTRL_BASE + flash::AR;
const ECR_ADDR: u32 = FLASH_CTRL_BASE + flash::ECR;
const FLASH_TIMEOUT: u32 = 1_000_000;

/// Failure during a data EEPROM write.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EepromError {
    /// The controller stayed busy past the poll limit.
    Timeout = 1,
    /// The controller reported a write protection error.
    WriteProtected = 2,
    /// The controller was in an unsafe state.
    ForbiddenControlBits = 3,
    /// The programmed byte did not match on readback.
    Verify = 4,
}

impl<const N: usize> EepromRegion<N> {
    fn cells(self) -> impl Iterator<Item = Cell> {
        self.range().map(Cell::at_offset)
    }

    /// Read the bytes in this region directly into `dst` without an intermediate stack copy.
    pub fn read_into(self, dst: &mut [u8; N]) {
        let start = self.range().start;
        for (i, slot) in dst.iter_mut().enumerate() {
            *slot = Cell::at_offset(start + i).read();
        }
    }

    /// Program changed bytes only. An empty region never unlocks the controller.
    ///
    /// # Errors
    ///
    /// Returns the first controller or verification failure.
    #[inline(never)]
    pub fn write(self, bytes: &[u8; N]) -> Result<(), EepromError> {
        if N != 0 {
            let session = Unlocked::acquire()?;
            for (cell, &value) in self.cells().zip(bytes) {
                if cell.read() != value {
                    session.program(cell, value)?;
                }
            }
        }
        Ok(())
    }

    /// Replace a record whose first byte is its commit marker.
    ///
    /// Changed body bytes are programmed only while the marker is invalid. The
    /// caller must reject any other marker, including an erased byte. Unchanged
    /// records require no programming.
    ///
    /// # Errors
    ///
    /// Returns the first controller or verification failure.
    #[inline(never)]
    pub fn write_header_last(self, bytes: &[u8; N]) -> Result<(), EepromError> {
        if N == 0 {
            return Ok(());
        }

        let session = Unlocked::acquire()?;
        let start = self.range().start;
        if self
            .cells()
            .zip(bytes)
            .all(|(cell, &value)| cell.read() == value)
        {
            return Ok(());
        }
        // Visit the marker twice in the same programming loop. The first visit
        // invalidates a previously committed record. The last commits the new
        // body. For a 16-byte record the compiler reduces % N to a bit mask.
        for step in 0..=N {
            let i = step % N;
            let cell = Cell::at_offset(start + i);
            let expected = bytes[i];
            let current = cell.read();
            if step == 0 && current != expected {
                continue;
            }
            let value = if step == 0 { !expected } else { expected };
            if current != value {
                session.program(cell, value)?;
            }
        }
        Ok(())
    }
}

/// Byte at an offset inside a checked region.
#[derive(Clone, Copy)]
struct Cell(u32);

impl Cell {
    fn at_offset(offset: usize) -> Self {
        Self(EEPROM_START + u32::from_ne_bytes(offset.to_ne_bytes()))
    }

    fn ptr(self) -> *mut u8 {
        core::ptr::without_provenance_mut(addr_to_usize(self.0))
    }

    fn read(self) -> u8 {
        // SAFETY: A Cell is a single byte in the data EEPROM mapping.
        unsafe { self.ptr().read_volatile() }
    }
}

fn wait_ready() -> Result<(), EepromError> {
    // Reload IWDG once per EEPROM wait so slow multi-byte mirrored saves never
    // trip the ~3 s watchdog, while a wedged FLASH_SR.BSY still times out.
    super::iwdg::Watchdog::pet();
    for _ in 0..=FLASH_TIMEOUT {
        // SAFETY: FLASH_SR is a readable status register.
        let status = unsafe { read(SR_ADDR) };
        if status & flash::SR_BSY == 0 {
            if status & flash::SR_ERR_MASK == 0 {
                return Ok(());
            }
            // SAFETY: writing ones clears the reported error flags.
            unsafe { write(SR_ADDR, flash::SR_ERR_MASK) };
            return Err(EepromError::WriteProtected);
        }
        cortex_m::asm::nop();
    }
    Err(EepromError::Timeout)
}

/// Relocks the controller on both success and early error returns.
struct Unlocked;

impl Unlocked {
    fn acquire() -> Result<Self, EepromError> {
        wait_ready()?;
        // SAFETY: FLASH_CR is a readable controller register.
        let cr = unsafe { read(FLASH_CR) };
        if cr & FLASH_CR_FORBIDDEN_MASK != 0 {
            return Err(EepromError::ForbiddenControlBits);
        }
        // Clear sticky status flags before unlocking (matches main-flash `.ramcode`).
        // SAFETY: writing ones to FLASH_SR clears WRPRTERR | EOP.
        unsafe { write(SR_ADDR, flash::SR_CLEAR_ALL) };
        if cr & flash::CR_LOCK != 0 {
            #[expect(
                clippy::multiple_unsafe_ops_per_block,
                reason = "atomic KEY1/KEY2 flash unlock pair"
            )]
            // SAFETY: these unlock the main flash controller; OPTKEYR is untouched.
            unsafe {
                write(KEY_ADDR, flash::KEY1);
                write(KEY_ADDR, flash::KEY2);
            }
        }
        // SAFETY: FLASH_CR is readable after unlock.
        if unsafe { read(FLASH_CR) } & flash::CR_UNSAFE_AFTER_UNLOCK != 0 {
            // SAFETY: relock the controller on abnormal state.
            unsafe { write(FLASH_CR, flash::CR_LOCK) };
            return Err(EepromError::ForbiddenControlBits);
        }
        let session = Self;
        wait_ready()?;
        Ok(session)
    }

    /// End the current EEPROM operation even when the wait failed.
    #[expect(
        clippy::unused_self,
        reason = "only the unlock guard may end an EEPROM operation"
    )]
    fn finish(&self) -> Result<(), EepromError> {
        let result = wait_ready();
        // SAFETY: the session exclusively controls EEPROM mode.
        unsafe { write(ECR_ADDR, 0) };
        result
    }

    fn program(&self, cell: Cell, value: u8) -> Result<(), EepromError> {
        // `acquire()` and `finish()` both end with `wait_ready()`, so the
        // controller is guaranteed idle entering both EEPROM phases.
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "atomic EEPROM erase trigger sequence"
        )]
        // SAFETY: the session owns the controller. Only the EEPROM erase mode
        // and start bit are written, and Cell bounds the erase to data EEPROM.
        unsafe {
            write(ECR_ADDR, flash::ECR_EEPROM_ER);
            write(AR_ADDR, cell.0);
            write(FLASH_CR, flash::CR_STRT);
        }
        self.finish()?;

        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "atomic EEPROM byte-program sequence"
        )]
        // SAFETY: the controller is idle and this is a byte in data EEPROM.
        unsafe {
            write(ECR_ADDR, flash::ECR_EEPROM_BPG);
            cell.ptr().write_volatile(value);
        }
        self.finish()?;
        if cell.read() == value {
            Ok(())
        } else {
            Err(EepromError::Verify)
        }
    }
}

impl Drop for Unlocked {
    fn drop(&mut self) {
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "atomic EEPROM exit and flash relock"
        )]
        // SAFETY: leave EEPROM mode and lock without replaying control bits.
        unsafe {
            write(ECR_ADDR, 0);
            write(FLASH_CR, flash::CR_LOCK);
        }
    }
}
