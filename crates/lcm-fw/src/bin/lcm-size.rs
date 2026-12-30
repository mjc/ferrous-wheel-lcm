//! Link the slice for size measurements only. This binary cannot boot a board.
#![cfg_attr(target_os = "none", no_std, no_main)]
#![cfg_attr(
    not(test),
    deny(
        clippy::as_conversions,
        clippy::cast_lossless,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )
)]

#[cfg(not(target_os = "none"))]
fn main() {
    eprintln!("Build lcm-size for thumbv6m-none-eabi.");
}

#[cfg(target_os = "none")]
mod target {
    use core::mem::MaybeUninit;
    use lcm_core::Board;
    use lcm_fw::Module;

    // SAFETY: private NOLOAD section kept by budget.ld. Only reserves storage.
    #[used]
    #[unsafe(link_section = ".bss.module")]
    static MODULE: MaybeUninit<Module> = MaybeUninit::uninit();

    // SAFETY: unique entry symbol in the measurement ELF. Never a reset handler.
    #[unsafe(no_mangle)]
    pub fn lcm_probe(module: &mut Module, byte: u8, start_slot: bool) {
        if start_slot {
            core::hint::black_box(module.request(Board::Adv2));
        } else {
            let _ = core::hint::black_box(module.push(Board::Adv2, byte));
        }
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        hk32f030m::hal::system::halt()
    }
}
