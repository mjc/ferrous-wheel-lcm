//! HK32F030M internal flash 128-byte page erase and halfword programming
//! executed from `.ramcode` in SRAM.
//!
//! Never touches Option Bytes (`FLASH_OPTKEYR` or `OPT*` bits in `FLASH_CR`).
//!
//! Because `lcm.ld` uses `KEEP(*(.ramcode))`, the `.ramcode` programmer is
//! emitted via [`crate::flash_ramcode!`] only in bootloader binaries so
//! dual-slot apps never link `.ramcode` or `FLASH_CTRL` constants.

use super::mmio::read;
use crate::memory::{EEPROM_END, EEPROM_START};
use crate::regs::{FLASH_CTRL_BASE, FLASH_WRPR_ADDR, flash};

/// Read a single byte from HK32F030M data EEPROM (`0x0C00_0000..0x0C00_01C0`).
///
/// Returns `None` if `address` lies outside [`EEPROM_START`]..[`EEPROM_END`].
#[inline]
#[must_use]
pub fn eeprom_read_byte(address: u32) -> Option<u8> {
    if !(EEPROM_START..EEPROM_END).contains(&address) {
        return None;
    }
    // SAFETY: `address` is verified to lie inside memory-mapped data EEPROM,
    // which is directly readable as bytes.
    Some(unsafe {
        core::ptr::without_provenance::<u8>(super::mmio::addr_to_usize(address)).read_volatile()
    })
}

/// Read `out.len()` contiguous bytes from HK32F030M data EEPROM starting at `address`.
///
/// Returns `false` without reading if the range escapes [`EEPROM_START`]..[`EEPROM_END`].
#[inline]
#[must_use]
pub fn eeprom_read(address: u32, out: &mut [u8]) -> bool {
    let Some(len) = u32::try_from(out.len()).ok() else {
        return false;
    };
    let Some(end) = address.checked_add(len) else {
        return false;
    };
    if address < EEPROM_START || end > EEPROM_END {
        return false;
    }
    for (i, dst) in out.iter_mut().enumerate() {
        let Some(off) = u32::try_from(i).ok() else {
            return false;
        };
        let Some(byte) = eeprom_read_byte(address + off) else {
            return false;
        };
        *dst = byte;
    }
    true
}

/// Wait for `FLASH_SR.BSY` to clear within [`flash::ER_PRG_TIMEOUT`] iterations.
///
/// Returns `true` when idle without `WRPRTERR`, or `false` on timeout or error.
#[cfg(target_os = "none")]
#[inline]
unsafe fn eeprom_wait_idle() -> bool {
    const SR: u32 = FLASH_CTRL_BASE + flash::SR;
    let mut remaining = flash::ER_PRG_TIMEOUT;
    // SAFETY: caller accesses `FLASH_SR` during an EEPROM operation.
    unsafe {
        while remaining != 0 {
            let sr = read(SR);
            if sr & flash::SR_BSY == 0 {
                return sr & flash::SR_ERR_MASK == 0;
            }
            remaining -= 1;
        }
    }
    false
}

/// Execute `op` with main flash unlocked and guaranteed `FLASH_ECR = 0` and
/// `FLASH_CR = FLASH_CR_LOCK` cleanup on every exit path.
///
/// Never touches `FLASH_OPTKEYR` or any Option Byte control bit.
///
/// # Safety
///
/// Interrupts must be masked and caller must authorize the EEPROM write.
#[cfg(target_os = "none")]
unsafe fn with_eeprom_unlocked(op: impl FnOnce() -> bool) -> bool {
    use super::mmio::write;
    const CR: u32 = FLASH_CTRL_BASE + flash::CR;
    const SR: u32 = FLASH_CTRL_BASE + flash::SR;
    const ECR: u32 = FLASH_CTRL_BASE + flash::ECR;

    // SAFETY: accesses HK32F030M flash/EEPROM control registers only; never
    // touches `FLASH_OPTKEYR` or forbidden `FLASH_CR` bits.
    unsafe {
        if !eeprom_wait_idle() {
            // Clear stale sticky error flags once before unlocking so a prior
            // failed operation cannot permanently block future EEPROM writes.
            write(SR, flash::SR_CLEAR_ALL);
            if read(SR) & flash::SR_BSY != 0 {
                return false;
            }
        }
        write(SR, flash::SR_CLEAR_ALL);
        write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY1);
        write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY2);
        let ok = if (read(CR) & flash::CR_UNSAFE_AFTER_UNLOCK) != 0 {
            false
        } else {
            let res = op();
            write(ECR, 0);
            res
        };
        write(CR, flash::CR_LOCK);
        ok
    }
}

/// Erase a single byte inside HK32F030M data EEPROM (`0x0C00_0000..0x0C00_01C0`).
///
/// Follows the vendor `EEPROM_EraseByte` sequence from `HK32F030Mxx_Library_V1.1.6`:
/// `FLASH->ECR = EEPROM_ER`, `FLASH->AR = address`, `FLASH->CR = STRT`, wait `!BSY`,
/// `FLASH->ECR = 0`. Executes from flash (EEPROM is separate from main flash).
///
/// # Safety
///
/// Caller must hold flash unlock and ensure interrupts are masked.
#[cfg(target_os = "none")]
unsafe fn eeprom_erase_byte_unlocked(address: u32) -> bool {
    use super::mmio::write;
    const CR: u32 = FLASH_CTRL_BASE + flash::CR;
    const SR: u32 = FLASH_CTRL_BASE + flash::SR;
    const AR: u32 = FLASH_CTRL_BASE + flash::AR;
    const ECR: u32 = FLASH_CTRL_BASE + flash::ECR;

    // SAFETY: caller verified `address` is inside data EEPROM and unlocked flash.
    unsafe {
        write(SR, flash::SR_CLEAR_ALL);
        write(ECR, flash::ECR_EEPROM_ER);
        write(AR, address);
        write(CR, flash::CR_STRT);
        let ok = eeprom_wait_idle();
        write(ECR, 0);
        ok
    }
}

/// Program a single byte inside HK32F030M data EEPROM (`0x0C00_0000..0x0C00_01C0`).
///
/// Follows the vendor `EEPROM_ProgramByte` sequence from `HK32F030Mxx_Library_V1.1.6`:
/// `FLASH->ECR = EEPROM_BPG`, `*(volatile u8 *)address = value`, wait `!BSY`,
/// `FLASH->ECR = 0`. Executes from flash (EEPROM is separate from main flash).
///
/// # Safety
///
/// Caller must hold flash unlock and ensure interrupts are masked.
#[cfg(target_os = "none")]
unsafe fn eeprom_program_byte_unlocked(address: u32, value: u8) -> bool {
    use super::mmio::write;
    const SR: u32 = FLASH_CTRL_BASE + flash::SR;
    const ECR: u32 = FLASH_CTRL_BASE + flash::ECR;

    // SAFETY: caller verified `address` is inside data EEPROM and unlocked flash.
    unsafe {
        write(SR, flash::SR_CLEAR_ALL);
        write(ECR, flash::ECR_EEPROM_BPG);
        core::ptr::without_provenance_mut::<u8>(super::mmio::addr_to_usize(address))
            .write_volatile(value);
        let ok = eeprom_wait_idle();
        write(ECR, 0);
        ok
    }
}

/// Erase one byte in HK32F030M data EEPROM (skipping if already `0xFF`) and
/// verify it no longer equals `previous_invalid` via readback.
///
/// # Safety
///
/// Interrupts must be masked and caller must authorize EEPROM modification.
#[cfg(target_os = "none")]
#[must_use]
pub unsafe fn eeprom_erase_byte(address: u32) -> bool {
    if !(EEPROM_START..EEPROM_END).contains(&address) {
        return false;
    }
    if eeprom_read_byte(address) == Some(0xff) {
        return true;
    }
    // SAFETY: `address` is inside data EEPROM and interrupts are masked.
    let ok = unsafe { with_eeprom_unlocked(|| eeprom_erase_byte_unlocked(address)) };
    ok && eeprom_read_byte(address) == Some(0xff)
}

/// Write `data` into HK32F030M data EEPROM starting at `address` using
/// per-byte skip-if-equal wear avoidance, erase-then-program, and full readback
/// verification.
///
/// Writes the trailing `commit_tail_len` bytes last (for example a trailing CRC)
/// so a power loss mid-write leaves the stored record invalid.
///
/// # Safety
///
/// Interrupts must be masked and caller must authorize EEPROM modification.
#[cfg(target_os = "none")]
#[must_use]
pub unsafe fn eeprom_write_and_verify(address: u32, data: &[u8], commit_tail_len: usize) -> bool {
    let Some(len) = u32::try_from(data.len()).ok() else {
        return false;
    };
    let Some(end) = address.checked_add(len) else {
        return false;
    };
    if address < EEPROM_START || end > EEPROM_END || commit_tail_len > data.len() {
        return false;
    }
    let body_len = data.len() - commit_tail_len;
    let mut needs_write = false;
    for (i, &want) in data.iter().enumerate() {
        let Some(off) = u32::try_from(i).ok() else {
            return false;
        };
        if eeprom_read_byte(address + off) != Some(want) {
            needs_write = true;
            break;
        }
    }
    if !needs_write {
        return true;
    }
    // SAFETY: range is verified inside `EEPROM_START..EEPROM_END`, interrupts are
    // masked, and `with_eeprom_unlocked` always clears `FLASH_ECR` and relocks.
    let ok = unsafe {
        with_eeprom_unlocked(|| {
            // Write body bytes first, then trailing commit/CRC bytes last so a
            // power loss mid-write leaves an invalid record.
            for idx in (0..body_len).chain(body_len..data.len()) {
                let Some(off) = u32::try_from(idx).ok() else {
                    return false;
                };
                let byte_addr = address + off;
                let want = data[idx];
                if eeprom_read_byte(byte_addr) == Some(want) {
                    continue;
                }
                if !eeprom_erase_byte_unlocked(byte_addr) {
                    return false;
                }
                if !eeprom_program_byte_unlocked(byte_addr, want) {
                    return false;
                }
            }
            true
        })
    };
    if !ok {
        return false;
    }
    // Full readback verification after relock.
    for (i, &want) in data.iter().enumerate() {
        let Some(off) = u32::try_from(i).ok() else {
            return false;
        };
        if eeprom_read_byte(address + off) != Some(want) {
            return false;
        }
    }
    true
}

/// Zero-sized proof that `.ramcode` has been copied from ROM into executable
/// SRAM and synchronized with `DSB` + `ISB`.
#[derive(Debug)]
pub struct RamcodeReady {
    _private: (),
}

const _: () = {
    assert!(core::mem::size_of::<RamcodeReady>() == 0);
};

/// Read the active-low flash write-protection bitmap (`FLASH_WRPR`).
#[inline]
#[must_use]
pub fn wrpr() -> u32 {
    // SAFETY: `FLASH_WRPR` is a read-only status register.
    unsafe { read(FLASH_WRPR_ADDR) }
}

/// Copy `.ramcode` from ROM into executable SRAM and synchronize instruction
/// pipelines via `cortex_m::asm::{dsb, isb}`, returning [`RamcodeReady`].
///
/// # Safety
///
/// Must be called once at reset when `lcm.ld` defines disjoint `ram_source`,
/// `ram_start`, and `ram_end` symbols before invoking the `.ramcode` programmer.
#[must_use]
pub unsafe fn copy_ramcode() -> RamcodeReady {
    unsafe extern "C" {
        static ram_source: u8;
        static mut ram_start: u8;
        static ram_end: u8;
    }
    let src_addr = (&raw const ram_source).addr();
    let dst_addr = (&raw mut ram_start).addr();
    let n = (&raw const ram_end).addr() - dst_addr;
    // SAFETY: linker reserves disjoint ROM and SRAM regions of identical size;
    // constructing integer-provenance pointers avoids UB from the 1-byte
    // `extern "C"` linker symbols, and volatile byte accesses avoid calls into
    // `__aeabi_memcpy`.
    unsafe {
        let mut i = 0;
        while i < n {
            let byte = core::ptr::without_provenance::<u8>(src_addr + i).read_volatile();
            core::ptr::without_provenance_mut::<u8>(dst_addr + i).write_volatile(byte);
            i += 1;
        }
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    RamcodeReady { _private: () }
}

/// Emit the `.ramcode` 128-byte page erase + halfword program + volatile
/// readback helper inside a bootloader binary.
///
/// Both the verify entry point and the nested SRAM routine require
/// [`$crate::MainFlashPage`] and `&RamcodeReady`; no raw-address entry point
/// is emitted.
#[macro_export]
macro_rules! flash_ramcode {
    () => {
        /// Erase, program, and read-back verify one validated 128-byte main-flash page.
        ///
        /// Requires `&RamcodeReady` from [`$crate::hal::flash::copy_ramcode`] so
        /// `.ramcode` cannot be called before it has been copied into SRAM, and
        /// [`$crate::MainFlashPage`] so Option Byte and non-flash addresses are
        /// unreachable through this programming boundary.
        ///
        /// # Safety
        ///
        /// - `page` proves physical alignment and main-flash bounds only; callers
        ///   must still prove `page` belongs to an inactive writable app slot
        ///   (never the bootloader or active slot).
        /// - `data` must live in SRAM and interrupts must be masked.
        unsafe fn program_and_verify_main_page(
            ready: &$crate::hal::flash::RamcodeReady,
            page: $crate::MainFlashPage,
            data: &[u8; $crate::PAGE_SIZE],
        ) -> bool {
            // Nested so surrounding firmware code cannot call the SRAM routine directly.
            // SAFETY: copied into executable SRAM (`.ramcode`) before use. This function
            // and inlined helpers must have no calls or constant data references into busy flash.
            #[inline(never)]
            #[unsafe(link_section = ".ramcode")]
            unsafe fn __hk32_program_ramcode(
                _ready: &$crate::hal::flash::RamcodeReady,
                page: $crate::MainFlashPage,
                data: &[u8; $crate::PAGE_SIZE],
            ) -> bool {
                use $crate::hal::mmio::{read, write};
                use $crate::regs::{FLASH_CTRL_BASE, flash};

                const CR: u32 = FLASH_CTRL_BASE + flash::CR;
                const SR: u32 = FLASH_CTRL_BASE + flash::SR;

                #[inline(always)]
                unsafe fn wait_idle() {
                    // SAFETY: polling `FLASH_SR.BSY` during flash erase/program;
                    // volatile MMIO reads cannot be elided, so no `nop` is needed.
                    unsafe { while read(SR) & flash::SR_BSY != 0 {} }
                }

                let dest = page.address();
                // SAFETY: accesses main-flash control registers and validated 128-byte page.
                unsafe {
                    wait_idle();
                    // Clear any stale sticky status flags before unlocking so a
                    // prior failed operation cannot brick subsequent attempts.
                    write(SR, flash::SR_CLEAR_ALL);
                    write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY1);
                    write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY2);
                    // Every post-unlock path flows through the single constant
                    // `CR_LOCK` write below (never read-modify-write forbidden bits).
                    let ok = 'flash: {
                        if (read(CR) & flash::CR_UNSAFE_AFTER_UNLOCK) != 0 {
                            break 'flash false;
                        }
                        write(SR, flash::SR_CLEAR_ALL);
                        write(CR, flash::CR_PER);
                        write(FLASH_CTRL_BASE + flash::AR, dest);
                        write(CR, flash::CR_PER | flash::CR_STRT);
                        wait_idle();
                        let sr = read(SR);
                        write(CR, 0);
                        if (sr & flash::SR_ERR_MASK) != 0 {
                            break 'flash false;
                        }
                        const {
                            assert!($crate::PAGE_SIZE.is_multiple_of(2));
                        }
                        let mut offset = 0usize;
                        while offset < $crate::PAGE_SIZE {
                            write(CR, flash::CR_PG);
                            // SAFETY: `PAGE_SIZE` is even and `offset` advances by 2
                            // while `offset < PAGE_SIZE`, so `offset` and `offset + 1`
                            // are in bounds; raw reads eliminate slice bounds checks in
                            // release builds, while unoptimized debug/overflow-checked
                            // builds remain unsupported inside `.ramcode`.
                            let p = data.as_ptr().add(offset);
                            let word = u16::from_le_bytes([*p, *p.add(1)]);
                            core::ptr::without_provenance_mut::<u16>(
                                $crate::hal::mmio::addr_to_usize(dest).wrapping_add(offset),
                            )
                            .write_volatile(word);
                            wait_idle();
                            let sr = read(SR);
                            write(CR, 0);
                            if (sr & flash::SR_ERR_MASK) != 0 {
                                break 'flash false;
                            }
                            offset = offset.wrapping_add(2);
                        }
                        true
                    };
                    write(CR, flash::CR_LOCK);
                    ok
                }
            }

            // SAFETY: caller guarantees inactive writable slot destination and SRAM input.
            if !unsafe { __hk32_program_ramcode(ready, page, data) } {
                return false;
            }
            let dest = $crate::hal::mmio::addr_to_usize(page.address());
            data.iter().enumerate().all(|(i, byte)| {
                // SAFETY: programming finished and the target page is readable.
                unsafe { core::ptr::without_provenance::<u8>(dest + i).read_volatile() == *byte }
            })
        }
    };
}
