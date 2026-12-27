//! HK32F030M register layout from HKMicroChip DFP 1.0.17, board pins from
//! surfdado/floatwheel 5e64fdc21 LCM/Code/Drive. Single owner, no interrupts.
use core::arch::global_asm;

#[cfg(any(
    feature = "xrv",
    feature = "gtv",
    feature = "adv2",
    feature = "adv-p42a",
    feature = "adv-dg40"
))]
compile_error!("the PintV binaries require only the pintv board feature");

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
pub fn off() -> ! {
    led(false);
    write(A + 0x28, 4);
    Halt()
}

pub fn tick() -> bool {
    read(TICK) & 0x10000 != 0
}
pub fn delay(ms: u32) {
    for _ in 0..ms {
        while !tick() {
            core::hint::spin_loop()
        }
    }
}
pub fn send(data: &[u8]) {
    for &b in data {
        while read(UART + 0x1c) & 0x80 == 0 {
            core::hint::spin_loop()
        }
        write(UART + 0x28, u32::from(b));
    }
}
pub fn receive(bytes: &mut [u8], mut ms: u32) -> Option<usize> {
    let mut n = 0;
    while ms != 0 {
        if tick() {
            ms -= 1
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
        bytes[n] = b;
        n += 1;
        if n >= 2 {
            let total = usize::from(bytes[1]) + 5;
            if total > bytes.len() {
                return None;
            }
            if total == n {
                return Some(n);
            }
        }
    }
    None
}
