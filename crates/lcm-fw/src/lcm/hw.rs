//! HK32F030M register layout from HKMicroChip DFP 1.0.17, board pins from
//! surfdado/floatwheel 5e64fdc21 LCM/Code/Drive. Single owner, no interrupts.

// ARM EABI memory helpers for this single-core Thumb target. Volatile byte
// accesses prevent LLVM from lowering these loops back into recursive
// __aeabi_memcpy / __aeabi_memset calls while keeping the helpers compact.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memcpy(dst: *mut u8, src: *const u8, mut n: usize) {
    while n != 0 {
        n -= 1;
        // SAFETY: caller guarantees valid non-overlapping byte ranges of length n.
        unsafe { dst.add(n).write_volatile(src.add(n).read_volatile()) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memcpy4(dst: *mut u8, src: *const u8, n: usize) {
    // SAFETY: byte copy covers word-aligned inputs.
    unsafe { __aeabi_memcpy(dst, src, n) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memcpy8(dst: *mut u8, src: *const u8, n: usize) {
    // SAFETY: byte copy covers doubleword-aligned inputs.
    unsafe { __aeabi_memcpy(dst, src, n) }
}

#[inline(never)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memset(dst: *mut u8, mut n: usize, c: i32) {
    let byte = c as u8;
    while n != 0 {
        n -= 1;
        // SAFETY: caller guarantees valid writable byte range of length n.
        unsafe { dst.add(n).write_volatile(byte) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memset4(dst: *mut u8, n: usize, c: i32) {
    // SAFETY: byte fill covers word-aligned inputs.
    unsafe { __aeabi_memset(dst, n, c) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memset8(dst: *mut u8, n: usize, c: i32) {
    // SAFETY: byte fill covers doubleword-aligned inputs.
    unsafe { __aeabi_memset(dst, n, c) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memclr(dst: *mut u8, n: usize) {
    // SAFETY: zero fill delegates to __aeabi_memset.
    unsafe { __aeabi_memset(dst, n, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memclr4(dst: *mut u8, n: usize) {
    // SAFETY: zero fill covers word-aligned inputs.
    unsafe { __aeabi_memset(dst, n, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memclr8(dst: *mut u8, n: usize) {
    // SAFETY: zero fill covers doubleword-aligned inputs.
    unsafe { __aeabi_memset(dst, n, 0) }
}

#[cfg(any(
    feature = "xrv",
    feature = "gtv",
    feature = "adv2",
    feature = "adv-p42a",
    feature = "adv-dg40"
))]
compile_error!("the LCM binaries require only the pintv board feature");

#[repr(C)]
#[derive(Clone, Copy)]
union Vector {
    sp: u32,
    handler: unsafe extern "C" fn() -> !,
}

unsafe extern "C" {
    fn Reset() -> !;
}

// SAFETY: linker places these 48 words first. The application inherits masked
// interrupts and the loader vectors. Both images stop on unexpected faults.
#[used]
#[unsafe(link_section = ".vectors")]
static VECTORS: [Vector; 48] = {
    let mut table = [Vector { handler: Halt }; 48];
    table[0] = Vector { sp: 0x2000_0800 };
    table[1] = Vector { handler: Reset };
    table
};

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
