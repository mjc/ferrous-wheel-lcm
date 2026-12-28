//! HK32F030M register layout from HKMicroChip DFP 1.0.17, board pins from
//! surfdado/floatwheel 5e64fdc21 LCM/Code/Drive. Single owner, no interrupts.
use core::arch::global_asm;

// SAFETY: ARM EABI helpers for this single-core Thumb target. Copy requires
// non-overlapping ranges. Byte accesses also cover the aligned 4/8 variants.
// Count down before each access, so zero lengths never touch either pointer.
// Only caller-saved r1-r3 and flags change. No stack or external calls.
global_asm!(
    r#"
    .syntax unified
    .thumb
    .section .text.__aeabi_memcpy,"ax",%progbits
    .p2align 1
    .global __aeabi_memcpy, __aeabi_memcpy4, __aeabi_memcpy8
    .thumb_func
__aeabi_memcpy:
    subs r2, #1
    bcc 2f
    ldrb r3, [r1, r2]
    strb r3, [r0, r2]
    b __aeabi_memcpy
2:  bx lr
    .thumb_set __aeabi_memcpy4, __aeabi_memcpy
    .thumb_set __aeabi_memcpy8, __aeabi_memcpy

    .section .text.__aeabi_memclr,"ax",%progbits
    .p2align 1
    .global __aeabi_memclr, __aeabi_memclr4, __aeabi_memclr8
    .global __aeabi_memset, __aeabi_memset4, __aeabi_memset8
    .thumb_func
__aeabi_memclr:
    movs r2, #0
    .thumb_func
__aeabi_memset:
    subs r1, #1
    bcc 2f
    strb r2, [r0, r1]
    b __aeabi_memset
2:  bx lr
    .thumb_set __aeabi_memclr4, __aeabi_memclr
    .thumb_set __aeabi_memclr8, __aeabi_memclr
    .thumb_set __aeabi_memset4, __aeabi_memset
    .thumb_set __aeabi_memset8, __aeabi_memset
"#
);

#[cfg(any(
    feature = "xrv",
    feature = "gtv",
    feature = "adv2",
    feature = "adv-p42a",
    feature = "adv-dg40"
))]
compile_error!("the LCM binaries require only the pintv board feature");

// SAFETY: linker places these 48 words first. The application inherits masked
// interrupts and the loader vectors. Both images stop on unexpected faults.
global_asm!(
    r#"
    .section .vectors,"a",%progbits
    .word 0x20000800
    .word Reset
    .rept 46
    .word Halt
    .endr
"#
);

// SAFETY: only vector target of this name in the linked binary.
#[unsafe(no_mangle)]
extern "C" fn Halt() -> ! {
    loop {
        core::hint::spin_loop()
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    Halt()
}

pub const A: usize = 0x4800_0000;
pub const C: usize = A + 0x800;

pub const UART: usize = 0x4001_3800;
pub const TICK: usize = 0xe000_e010;

// Only private register constants and the factory trim word reach these helpers.
#[inline(always)]
pub fn read(addr: usize) -> u32 {
    // SAFETY: all call sites use readable, word-aligned HK32 registers or trim.
    unsafe { core::ptr::read_volatile(addr as *const u32) }
}
#[inline(always)]
pub fn write(addr: usize, value: u32) {
    // SAFETY: all call sites use aligned writable registers owned by this loop.
    unsafe { core::ptr::write_volatile(addr as *mut u32, value) }
}

pub fn pressed() -> bool {
    read(C + 0x10) & 8 == 0
}
pub fn led(on: bool) {
    write(if on { A + 0x28 } else { A + 0x18 }, 2)
}
#[inline(always)]
pub fn off() -> ! {
    led(false);
    write(A + 0x28, 4);
    Halt()
}

pub fn tick() -> bool {
    read(TICK) & 0x10000 != 0
}
pub fn delay(mut ms: u32) {
    while ms != 0 {
        if tick() {
            ms -= 1;
        }
    }
}
pub fn send(data: &[u8]) {
    for &b in data {
        while read(UART + 0x1c) & 0x80 == 0 {}
        write(UART + 0x28, u32::from(b));
    }
}
pub fn receive(bytes: &mut [u8], mut ms: u32) -> Option<usize> {
    if bytes.len() < 5 {
        return None;
    }
    let mut n = 0;
    let mut total = bytes.len();
    while ms != 0 {
        if tick() {
            ms -= 1;
        }
        let status = read(UART + 0x1c);
        if status & 15 != 0 {
            write(UART + 0x20, 15);
            let _ = read(UART + 0x24);
            return None;
        }
        if status & 32 == 0 {
            continue;
        }
        let b = read(UART + 0x24) as u8;
        if n == 0 && b != 2 {
            continue;
        }
        if n == 1 {
            total = usize::from(b) + 5;
            if total > bytes.len() {
                return None;
            }
        }
        *bytes.get_mut(n)? = b;
        n += 1;
        if n == total {
            return Some(n);
        }
    }
    None
}
