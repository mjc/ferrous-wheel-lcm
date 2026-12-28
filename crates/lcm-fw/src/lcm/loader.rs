//! Bench-only LCM recovery loader. Never invoked by a riding app command.
#![cfg_attr(target_os = "none", no_std, no_main)]
#[cfg(not(target_os = "none"))]
fn main() {}
#[cfg(target_os = "none")]
mod hw;
#[cfg(target_os = "none")]
mod target {
    use super::hw::*;
    use core::arch::asm;
    use lcm_fw::recovery::{
        BASE, CONFIRM, PAGE, REQUEST, RESPONSE, SLOT, Slots, Step, Storage, Transfer, selected,
    };

    const B: usize = A + 0x400;
    const D: usize = A + 0xc00;
    const RCC: usize = 0x4002_1000;
    const FLASH: usize = 0x4002_2000;
    // One active-low bit per four pages. Protect pages 0..64 and leave the
    // two application slots writable. This firmware never alters option bytes.
    const LOADER_ONLY: u32 = 0xffff0000;
    #[inline(never)]
    fn field(reg: usize, mask: u32, value: u32) {
        write(reg, (read(reg) & !mask) | value)
    }
    #[inline(never)]
    fn tx(data: &[u8]) {
        send(data)
    }
    #[inline(never)]
    fn wait(ms: u32) {
        delay(ms)
    }
    #[inline(never)]
    fn lock_gpio(port: usize) {
        const LCKR: usize = 0x1c;
        write(port + LCKR, 0x0001_ffff);
        write(port + LCKR, 0x0000_ffff);
        write(port + LCKR, 0x0001_ffff);
        let _ = read(port + LCKR);
    }
    fn init() {
        // SAFETY: reset path only. SysTick and UART are polled throughout.
        unsafe { asm!("cpsid i", options(nostack, nomem)) }
        // Enable GPIOA, GPIOB (SWCLK PB5), GPIOC, GPIOD clocks so all ports can be locked.
        field(RCC + 0x14, 0, 0x1e0000);
        field(RCC + 0x18, 0, 1 << 14);
        field(C + 12, 3 << 6, 1 << 6);
        field(C, 3 << 6, 0);
        // Latch PA2 high only on a physical start (or immediately on bench-ota).
        // Never enable charging (PC5).
        write(C + 0x28, 0xe0);
        field(C, 0xfc00, 0x5400);
        #[cfg(not(feature = "bench-ota"))]
        while !pressed() {
            core::hint::spin_loop()
        }
        write(A + 0x18, 6);
        field(A, 0x3c, 0x14);

        // Vendor SystemInit uses HSI32, HCLK=PCLK, flash interface clock /8.
        field(FLASH, 7, 2);
        let trim = read(0x1fff_f820);
        if trim & (trim >> 16) == 0 {
            field(RCC, 0x3ff8, (trim & 0x7ff) << 3)
        }
        while read(RCC) & 2 == 0 {
            core::hint::spin_loop()
        }
        field(RCC + 0xe8, 0x7800, 7 << 11);
        field(RCC + 4, 0x7f3, 0);
        field(RCC + 0x30, 3, 0);
        field(D + 0x20, 0x0f00_00f0, 0x0100_0010);
        field(D + 4, 0x42, 0x40);
        field(D, 0x300c, 0x2008);
        write(UART, 0);
        write(UART + 12, 278); // 32 MHz / 115200
        write(UART, 13);
        write(TICK + 4, 31999);
        write(TICK + 8, 0);
        write(TICK, 5);
    }

    // SAFETY: unique fixed marker checked by the factory packaging tool.
    #[used]
    #[unsafe(link_section = ".marker")]
    static MARKER: [u8; 8] = *b"PVLDR001";

    struct Flash;

    impl Storage for Flash {
        fn slots(&self) -> &Slots {
            // SAFETY: two contiguous 4 KiB slots in memory-mapped internal flash.
            // The exclusive replace borrow prevents reads across a write.
            unsafe { &*(BASE as *const Slots) }
        }
        fn replace(&mut self, slot: u8, page: u8, data: &[u8; PAGE]) -> bool {
            let wrpr_ok = cfg!(feature = "bench-ota") || read(FLASH + 32) == LOADER_ONLY;
            if slot > 1 || usize::from(page) >= SLOT / PAGE || !wrpr_ok {
                return false;
            }
            let offset = usize::from(page) * PAGE;
            let dest = BASE as usize + usize::from(slot) * SLOT + offset;
            // SAFETY: page is aligned, range checked, and never in the loader.
            // Input is in RAM. No interrupts execute from flash during programming.
            if !unsafe { program(dest, data) } {
                return false;
            }
            data.iter().enumerate().all(|(i, byte)| {
                // SAFETY: programming finished and the checked page is readable.
                // Force a fresh flash read for each byte of the comparison.
                unsafe { core::ptr::read_volatile((dest + i) as *const u8) == *byte }
            })
        }
    }

    // SAFETY: copied into executable SRAM before use. This function and inlined
    // helpers must have no calls or constant data references into busy flash.
    #[inline(never)]
    #[unsafe(link_section = ".ramcode")]
    unsafe fn program(dest: usize, data: &[u8; PAGE]) -> bool {
        const CR: usize = FLASH + 16;
        const SR: usize = FLASH + 12;
        #[inline(always)]
        fn ready() -> bool {
            while read(SR) & 1 != 0 {
                core::hint::spin_loop()
            }
            read(SR) & 0x14 == 0
        }
        if !ready() {
            return false;
        }
        write(FLASH + 4, 0x45670123);
        write(FLASH + 4, 0xcdef89ab);
        // Refuse if flash remained locked or any option-byte bit (OPTWRE/OPTER/OPTPG) is set.
        if read(CR) & 0x2b0 != 0 {
            return false;
        }
        write(SR, 0x34);
        write(CR, 2);
        write(FLASH + 20, dest as u32);
        write(CR, 0x42);
        let mut ok = ready();
        write(CR, 0);
        for (i, pair) in data.as_chunks::<2>().0.iter().enumerate() {
            if !ok {
                break;
            }
            write(CR, 1);
            // SAFETY: aligned halfword in the exclusively owned 128-byte page.
            unsafe {
                core::ptr::write_volatile(
                    (dest + 2 * i) as *mut u16,
                    u16::from_le_bytes([pair[0], pair[1]]),
                )
            }
            ok = ready();
            write(CR, 0);
        }
        write(CR, 128);
        ok
    }

    fn prepare_ram() {
        unsafe extern "C" {
            static ram_source: u8;
            static mut ram_start: u8;
            static ram_end: u8;
        }
        let dst = &raw mut ram_start;
        let n = (&raw const ram_end as usize) - (dst as usize);
        // SAFETY: linker reserves disjoint ROM and RAM regions of identical size.
        unsafe {
            core::ptr::copy_nonoverlapping(&raw const ram_source, dst, n);
            core::arch::asm!("dsb", "isb", options(nostack));
        }
    }

    #[inline(never)]
    fn maintenance(flash: &mut Flash, initial_polls: u16) {
        let key = &[0u8; 32];
        let Some(mut session) = Transfer::start(key, flash.slots()) else {
            return;
        };
        let mut rx = [0; RESPONSE];
        let mut limit = initial_polls;
        let mut count = 0u16;
        while count < limit {
            led(count & 1 == 0);
            let req: &mut [u8; REQUEST] = (&mut rx[..REQUEST]).try_into().unwrap();
            session.request_into(req);
            tx(req);
            count += 1;
            if receive(&mut rx, 150) != Some(RESPONSE) {
                continue;
            }
            match session.accept(key, flash, &rx) {
                Step::Next => limit = 600,
                Step::Retry => (),
                Step::Failed => return,
                Step::Installed => {
                    let frame: &mut [u8; CONFIRM] = (&mut rx[..CONFIRM]).try_into().unwrap();
                    if session.confirm_into(key, frame) {
                        for _ in 0..3 {
                            tx(frame);
                            wait(10);
                        }
                    }
                    return;
                }
            }
        }
    }

    // SAFETY: unique reset target. No mutable statics require initialization.
    #[unsafe(no_mangle)]
    pub extern "C" fn Reset() -> ! {
        init();
        prepare_ram();
        let mut flash = Flash;
        let key = &[0u8; 32];
        let mut held = 0;
        while pressed() && held < 4000 {
            wait(1);
            held += 1
        }
        let wrpr_ok = cfg!(feature = "bench-ota") || read(FLASH + 32) == LOADER_ONLY;
        if held == 4000 {
            led(true);
            while pressed() {
                core::hint::spin_loop()
            }
            if wrpr_ok {
                maintenance(&mut flash, 600)
            }
        } else if cfg!(feature = "bench-ota") {
            // Brief bench-only boot poll window (~3 s) so an armed BLE bridge
            // can deliver an update immediately after reset without holding PC3.
            maintenance(&mut flash, 20)
        }
        if let Some((slot, _)) = selected(key, flash.slots()) {
            // Freeze GPIO pin modes, alternate functions, and pulls until reset.
            lock_gpio(A);
            lock_gpio(B);
            lock_gpio(C);
            lock_gpio(D);
            let address = BASE + u32::from(slot) * SLOT as u32;
            // SAFETY: selected authenticated the slot and checked both vectors.
            // Reset MSP immediately before the non-returning branch.
            unsafe {
                core::arch::asm!(
                    "ldr r1, [r0, #4]","ldr r0, [r0]","msr msp, r0","bx r1",
                    in("r0") address,options(noreturn)
                )
            }
        }
        off()
    }
}
