//! Stage-1 hardware initialization, recovery indication and handoff.
mod button;
mod frame;
mod install;
mod manifest;
mod registers;
mod transport;

use hk32f030m::hal::{
    clock::{self, BootPeripherals, ResetFlags},
    gpio,
    iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
    system,
    time::MillisecondTick,
};
use hk32f030m::regs::{GPIOA_BASE, GPIOC_BASE, GPIOD_BASE};
use install::maintenance;
use lcm_fw::{
    board::{StatusLed, status_bar, wait_for_wake},
    signal::ActiveOutput,
};
use lcm_protocol::update::{BL_SLOT_A_MAGIC, BL_VERSION_CURRENT, BOOTLOADER_PAGES_U8};
use registers::{GPIOC_RESET_MASK, STARTUP};
use vesc_leds::Grb;

const CLOCK_WAIT_LIMIT: u32 = 1 << 16;

#[expect(
    clippy::panic,
    reason = "non-zero timing constants are compile-time checked"
)]
const fn nonzero_u32(value: u32) -> core::num::NonZeroU32 {
    match core::num::NonZeroU32::new(value) {
        Some(value) => value,
        None => panic!("timing constants must be nonzero"),
    }
}
const IWDG_RELOAD_3S: IwdgReload = IwdgReload::new(1335);

hk32f030m::boot_bl_image!(
    magic = BL_SLOT_A_MAGIC,
    bl_version = BL_VERSION_CURRENT,
    app_start_page = BOOTLOADER_PAGES_U8,
    entry = bootloader_main,
);

#[inline(never)]
fn led(on: bool) {
    // Steady dim cyan-blue (G=16, R=0, B=32) on the 10-LED WS2812 status bar + PA1 LED.
    // Never strobe the full bar (photosensitive epilepsy safety).
    const RECOVERY: Grb = Grb::new(0, 16, 32);
    StatusLed::default().set_active(on);
    #[expect(unsafe_code, reason = "interrupts remain masked from bootloader reset")]
    // SAFETY: interrupts stay masked from reset through the entire bootloader.
    let cs = unsafe { hk32f030m::cortex_m::interrupt::CriticalSection::new() };
    status_bar().fill_grb_masked::<10>(if on { RECOVERY } else { Grb::OFF }, cs);
}

#[inline(always)]
fn power_off(tick: &MillisecondTick) -> ! {
    // Clear status bar + PA1 LED before dropping power latch;
    // PA2 (power latch) + PA3 (buzzer) LOW; PC6/PC7 (headlights) LOW;
    // PC5 remains a floating input on every board.
    led(false);
    gpio::reset_pins::<GPIOA_BASE, 0x000c>();
    gpio::reset_pins::<GPIOC_BASE, GPIOC_RESET_MASK>();
    wait_for_wake(tick)
}

#[inline(always)]
fn boot_verified_app(entry: manifest::VerifiedEntry, _ports_locked: gpio::PortsLocked) -> ! {
    // Arm software IWDG (~3.0 s: Div256 + 1335) before booting app, then jump.
    Watchdog::start(IwdgPrescaler::Div256, IWDG_RELOAD_3S);
    #[expect(
        unsafe_code,
        reason = "jump to verified app Thumb entry with locked GPIO"
    )]
    // SAFETY: `entry` is produced only by full manifest verification; `_ports_locked`
    // is produced only after the GPIO lock sequence succeeds. IRQs remain disabled.
    unsafe {
        system::jump_with_msp(hk32f030m::INITIAL_MSP, entry.address())
    }
}

#[inline(always)]
fn bootloader_main() -> ! {
    system::disable_interrupts();
    #[expect(unsafe_code, reason = "reset-entry reset cause read and clear")]
    // SAFETY: reset entry owns RCC and reads the reset cause once.
    let reset_flags = unsafe { clock::ResetFlags::take() };
    #[expect(unsafe_code, reason = "reset-entry 32 MHz HSI and 2 WS flash init")]
    // SAFETY: interrupts are masked at reset entry before flash/clock dividers depend on HSI.
    unsafe {
        clock::init_hsi_32mhz(CLOCK_WAIT_LIMIT)
    };
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "apply verified RCC divider and clock-gate table"
    )]
    // SAFETY: Reset entry owns RCC and has initialized HSI and flash timing.
    unsafe {
        STARTUP.configure_clocks();
        clock::wait_for_hsi_clock(CLOCK_WAIT_LIMIT);
    }
    #[expect(unsafe_code, reason = "initialize bootloader polling peripherals")]
    // SAFETY: reset entry exclusively owns SysTick and USART1, with their clocks ready.
    let periph = unsafe { BootPeripherals::initialize_32mhz() };
    gpio::reset_pins::<GPIOC_BASE, GPIOC_RESET_MASK>();
    #[expect(unsafe_code, reason = "apply verified pre-boot PORT_C table")]
    // SAFETY: GPIO clocks are enabled and reset entry owns GPIO. Headlights are preset low.
    unsafe {
        STARTUP.configure_first_gpio()
    };

    if reset_flags.is_cold_boot() {
        // Wake immediately on button press (preserving the 4 s recovery hold check),
        // or latch PA2 unconditionally after a 500 ms settle window for BMS/charger wakes.
        button::wait_for_wake_press(&periph.tick);
    }

    gpio::reset_pins::<GPIOA_BASE, 0x0008>();
    gpio::set_pins::<GPIOA_BASE, 0x0006>();
    gpio::reset_pins::<GPIOD_BASE, { 1 << 4 }>();
    #[expect(unsafe_code, reason = "apply verified post-boot PORT_A/B/D table")]
    // SAFETY: GPIO clocks are enabled and reset entry owns GPIO. Output levels are preset above.
    unsafe {
        STARTUP.configure_second_gpio()
    };

    if let Some(entry) = maintenance(&periph.uart1, &periph.tick, reset_flags) {
        #[expect(
            unsafe_code,
            reason = "lock GPIO before handing off to the application"
        )]
        // SAFETY: startup enabled all GPIO clocks and retains exclusive access.
        if let Some(ports_locked) = unsafe { gpio::lock_boot_ports() } {
            boot_verified_app(entry, ports_locked);
        }
    }
    power_off(&periph.tick);
}
