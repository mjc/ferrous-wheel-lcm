//! Stage-1 hardware initialization, recovery indication and handoff.
mod button;
mod frame;
mod install;
mod manifest;
mod registers;
mod transport;

use hk32f030m::hal::{
    clock::{self, BootPeripherals},
    gpio,
    iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
    mmio, system,
    time::MillisecondTick,
};
use hk32f030m::regs::{
    BaudDivider, GPIO_LCKR, GPIO_LCKR_ALL_PINS, GPIO_LCKR_LOCK_KEY, GPIOA_BASE, GPIOB_BASE,
    GPIOC_BASE, GPIOD_BASE, RCC_BASE, SysTickReload, USART1_BASE, rcc, usart1,
};
use install::maintenance;
use lcm_fw::{
    board::{StatusLed, status_bar, wait_for_wake},
    signal::ActiveOutput,
};
use lcm_protocol::update::{BL_SLOT_A_MAGIC, BL_VERSION_CURRENT, BOOTLOADER_PAGES_U8};
use registers::{GPIOC_RESET_MASK, RegOpSection, apply_reg_ops};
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

#[derive(Clone, Copy)]
struct ResetFlags(u32);

impl ResetFlags {
    const SFT: u32 = rcc::CSR_SFTRSTF;
    const IWDG: u32 = rcc::CSR_IWDGRSTF;

    #[inline(always)]
    const fn is_cold_boot(self) -> bool {
        self.0 & (Self::IWDG | Self::SFT) == 0
    }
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

const SYST_CSR: u32 = 0xe000_e010;
const SYST_RVR: u32 = 0xe000_e014;
const SYST_CVR: u32 = 0xe000_e018;
const SYST_RELOAD_1KHZ: u32 = SysTickReload::from_hz(32_000_000, nonzero_u32(1_000)).raw();
const USART1_BRR_115200: u32 = BaudDivider::from_pclk(32_000_000, nonzero_u32(115_200)).raw();

#[inline(always)]
fn lock_ports() -> Option<PortsLocked> {
    let locked_val = GPIO_LCKR_LOCK_KEY | GPIO_LCKR_ALL_PINS;
    let mut port = GPIOA_BASE;
    while port <= GPIOD_BASE {
        let lckr = port + GPIO_LCKR;
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "GPIOx_LCKR lock sequence on ports A..D"
        )]
        // SAFETY: HK32F030M vendor `GPIO_PinLockConfig` sequence
        // (LCKK=1, LCKK=0, LCKK=1, 2 reads; bits 7:0 only per UM §8.3.8).
        // All four GPIO clocks were enabled by `RCC_OPS`.
        let r2 = unsafe {
            mmio::write(lckr, locked_val);
            mmio::write(lckr, GPIO_LCKR_ALL_PINS);
            mmio::write(lckr, locked_val);
            let _ = mmio::read(lckr);
            mmio::read(lckr)
        };
        // Only require confirmation on ports A and B; HK32F030M's vendor driver
        // (`GPIO_PinLockConfig`) does not guarantee `GPIOx_LCKR` lock readback on C/D.
        if port < GPIOC_BASE && (r2 & locked_val) != locked_val {
            return None;
        }
        port += GPIOB_BASE - GPIOA_BASE;
    }
    Some(PortsLocked)
}

struct PortsLocked;

#[inline(always)]
fn boot_verified_app(entry: manifest::VerifiedEntry, _ports_locked: PortsLocked) -> ! {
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
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "reset-entry RCC_CSR read and clear"
    )]
    // SAFETY: reset entry owns `RCC_CSR` and reads/clears reset cause flags once.
    let reset_flags = unsafe {
        let csr = mmio::read(RCC_BASE + rcc::CSR);
        mmio::write(RCC_BASE + rcc::CSR, csr | rcc::CSR_RMVF);
        ResetFlags(csr)
    };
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
    // SAFETY: `RegOpSection::Rcc` configures clock dividers and enables GPIO/USART1 clocks.
    unsafe {
        apply_reg_ops(RegOpSection::Rcc);
        let mut wait = CLOCK_WAIT_LIMIT;
        while mmio::read(RCC_BASE + rcc::CFGR) & rcc::CFGR_SWS_MASK != rcc::CFGR_SWS_HSI {
            if wait == 0 {
                system::sys_reset();
            }
            wait -= 1;
        }
    }
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "initialize SysTick and USART1 before claiming handles"
    )]
    // SAFETY: `SysTick` and `USART1` are clocked by `RegOpSection::Rcc`; initialize
    // 1 ms tick and 115200 8N1 polling before claiming `BootPeripherals`.
    let periph = unsafe {
        mmio::write(SYST_RVR, SYST_RELOAD_1KHZ);
        mmio::write(SYST_CVR, 0);
        mmio::write(SYST_CSR, 5);
        mmio::write(USART1_BASE + usart1::BRR, USART1_BRR_115200);
        mmio::write(USART1_BASE + usart1::CR1, usart1::CR1_ENABLE_TX_RX);
        BootPeripherals::from_bootloader()
    };
    gpio::reset_pins::<GPIOC_BASE, GPIOC_RESET_MASK>();
    #[expect(unsafe_code, reason = "apply verified pre-boot PORT_C table")]
    // SAFETY: `RegOpSection::PreGpio` holds compile-time SWD-checked `PORT_C` ops.
    unsafe {
        apply_reg_ops(RegOpSection::PreGpio)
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
    // SAFETY: `RegOpSection::PostGpio` holds compile-time SWD-checked `PORT_A/B/D` ops.
    unsafe {
        apply_reg_ops(RegOpSection::PostGpio)
    };

    if let Some(entry) = maintenance(&periph.uart1, &periph.tick, reset_flags)
        && let Some(ports_locked) = lock_ports()
    {
        boot_verified_app(entry, ports_locked);
    }
    power_off(&periph.tick);
}
