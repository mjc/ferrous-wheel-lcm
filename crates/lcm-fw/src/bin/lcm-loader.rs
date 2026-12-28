//! Dual-slot HK32F030MF4P6 LCM recovery bootloader.
//!
//! Responsibilities:
//! 1. Initialize clocks, peripherals (`USART1`, `TIM1`, `ADC1`, `GPIOA..D`),
//!    power latch (`PA2`), and 1 ms SysTick while preserving SWD (`PB5`/`PD5`)
//!    and keeping the charge MOSFET (`PC5`) strictly LOW.
//! 2. Handle physical button holds on startup:
//!    - `1.5..4.0 s` (fast green blink): boot older fallback slot for this boot.
//!    - `>= 4.0 s` (solid green) or brief `bench-ota` boot poll: enter inactive-slot
//!      UART maintenance mode.
//! 3. Auto-fallback to the older slot on `RCC_CSR.IWDGRSTF`; otherwise arm
//!    software `IWDG` (~3 s) when a fallback slot exists.
//! 4. Lock `GPIOA`/`GPIOB` via `GPIOx_LCKR` (attempting `GPIOC`/`GPIOD` where
//!    supported) and bootload the selected slot.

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
fn main() {}

#[cfg(target_os = "none")]
mod target {
    use hk32f030m::PAGE_SIZE;
    use hk32f030m::hal::{
        flash::{self, RamcodeReady},
        gpio::{LockedGpio, UnlockedGpio},
        iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
        system,
        time::MillisecondTick,
        usart::Uart1Ready,
    };
    use hk32f030m::regs::LOADER_PROTECTED;
    use lcm_fw::board::{
        PowerButton, StatusLed, TX_TIMEOUT_MS, drain_rx, init_loader_hardware, power_off,
        receive_short_frame, write_bytes_timeout,
    };
    use lcm_fw::recovery::{
        BOOT_PREF_ADDR, BOOT_PREF_CRC_LEN, BOOT_PREF_LEN, BOOT_SLOT_ACK_LEN, BOOT_SLOT_SET_LEN,
        BootCandidates, BootSlotAck, BootSlotStatus, CONFIRM_LEN, LOADER_MARKER, PageIndex,
        REQUEST_LEN, RESPONSE_LEN, SLOTS_BASE, SlotId, Slots, Step, Storage, Transfer,
        decode_boot_pref, decode_boot_slot_set, encode_boot_pref, inspect_slots, slot_is_valid,
        valid_slot_mask,
    };
    use lcm_fw::signal::{ActiveInput, ActiveOutput};

    /// Watchdog reload (~3.0 s at HK32's ~114 kHz LSI with `/256` prescaler).
    const IWDG_RELOAD_3S: IwdgReload = IwdgReload::new(1335);
    /// Minimum startup hold (`ms`) to boot the older fallback slot.
    const FALLBACK_HOLD_MIN_MS: u16 = 1500;
    /// Startup hold (`ms`) required to enter UART maintenance mode.
    const MAINTENANCE_HOLD_MS: u16 = 4000;
    /// Bitmask blinking the status LED every 64 ms during the fallback hold window.
    const FALLBACK_BLINK_MASK: u16 = 64;
    /// Maximum poll iterations while waiting for maintenance transfer frames.
    const MAINTENANCE_MAX_POLLS: u16 = 600;
    /// Brief bench-only boot poll window (~3 s) for automated OTA after reset.
    const BENCH_BOOT_POLLS: u16 = 20;
    /// Receive timeout per maintenance poll frame (`ms`).
    const POLL_TIMEOUT_MS: u32 = 150;
    /// Number of redundant completion frames emitted after committing a slot.
    const CONFIRM_REPEAT_COUNT: usize = 3;
    /// Delay between redundant completion frames (`ms`).
    const CONFIRM_GAP_MS: u32 = 10;

    /// Startup boot target chosen from the reset cause and `PC3` button hold time.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BootSelection {
        /// Boot the newest verified slot normally (honoring any one-boot EEPROM choice).
        Primary,
        /// Boot the older fallback slot for this boot only.
        Fallback,
        /// Enter inactive-slot UART maintenance mode before booting.
        Maintenance,
    }

    /// Outcome of a loader maintenance / boot-poll session.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum MaintenanceOutcome {
        /// No OTA install or boot-slot update completed.
        None,
        /// A new firmware image was installed and confirmed.
        Installed,
        /// A valid one-boot slot selection was written, read back, and acknowledged.
        BootSlotSelected,
    }

    hk32f030m::boot_image!(marker = LOADER_MARKER, entry = loader_main);
    hk32f030m::flash_ramcode!();

    fn flash_slots() -> &'static Slots {
        // SAFETY: two contiguous 4 KiB slots in memory-mapped internal flash.
        // Never held across `OtaFlash::replace` (which requires `&mut OtaFlash`).
        unsafe {
            &*core::ptr::without_provenance::<Slots>(hk32f030m::hal::mmio::addr_to_usize(
                SLOTS_BASE,
            ))
        }
    }

    /// Zero-sized capability proving `.ramcode` is resident in SRAM and the
    /// loader region is write-protected (`FLASH_WRPR == LOADER_PROTECTED` on
    /// production builds).
    struct OtaFlash {
        ramcode: RamcodeReady,
    }

    const _: () = {
        assert!(core::mem::size_of::<OtaFlash>() == 0);
    };

    impl OtaFlash {
        fn try_new(ramcode: RamcodeReady) -> Option<Self> {
            (cfg!(feature = "bench-ota") || flash::wrpr() == LOADER_PROTECTED)
                .then_some(Self { ramcode })
        }
    }

    impl Storage for OtaFlash {
        fn slots(&self) -> &Slots {
            flash_slots()
        }

        fn replace(&mut self, slot: SlotId, page: PageIndex, data: &[u8; PAGE_SIZE]) -> bool {
            // SAFETY: `slot.flash_page(page)` is statically validated 128-byte-aligned inside
            // inactive app flash, `data` is in SRAM, `self.ramcode` proves `.ramcode` was
            // copied at boot, `OtaFlash::try_new` verified `FLASH_WRPR`, and interrupts are masked.
            unsafe { program_and_verify_main_page(&self.ramcode, slot.flash_page(page), data) }
        }
    }

    #[inline(always)]
    fn boot_slot(locked: LockedGpio, slot: SlotId, arm_watchdog: bool) -> ! {
        if arm_watchdog {
            Watchdog::start(IwdgPrescaler::Div256, IWDG_RELOAD_3S);
        }
        // SAFETY: `inspect_slots` verified the slot's MSP and Thumb reset vector,
        // and `locked` proves `GPIOA`/`GPIOB` passed `LCKK` verification.
        unsafe { system::bootload(locked, slot.base_page()) }
    }

    #[inline(always)]
    fn button_pressed() -> bool {
        PowerButton::default().is_active()
    }

    #[inline(always)]
    fn set_led(on: bool) {
        StatusLed::default().set_active(on);
    }

    #[inline(never)]
    fn read_boot_pref() -> Option<SlotId> {
        let mut buf = [0u8; BOOT_PREF_LEN];
        if !flash::eeprom_read(BOOT_PREF_ADDR, &mut buf) {
            return None;
        }
        decode_boot_pref(&buf)
    }

    #[inline(never)]
    fn write_boot_pref(slot: SlotId) -> bool {
        let record = encode_boot_pref(slot);
        // SAFETY: interrupts are masked inside `lcm-loader`, caller proved the
        // loader is authorized to write (`WRPR == LOADER_PROTECTED` on production),
        // and `BOOT_PREF_ADDR..+8` lies inside the final 8 bytes of data EEPROM.
        unsafe { flash::eeprom_write_and_verify(BOOT_PREF_ADDR, &record, BOOT_PREF_CRC_LEN) }
    }

    #[inline(never)]
    fn clear_boot_pref() -> bool {
        if read_boot_pref().is_none() {
            return true;
        }
        // SAFETY: interrupts are masked inside `lcm-loader` and caller checked
        // write authorization; erasing byte 0 invalidates the magic tag and CRC.
        unsafe { flash::eeprom_erase_byte(BOOT_PREF_ADDR) && read_boot_pref().is_none() }
    }

    #[inline(never)]
    fn emit_repeat(uart: &Uart1Ready, tick: &MillisecondTick, frame: &[u8]) {
        for _ in 0..CONFIRM_REPEAT_COUNT {
            if !write_bytes_timeout(uart, tick, frame, TX_TIMEOUT_MS) {
                return;
            }
            tick.wait_ms_at_least(CONFIRM_GAP_MS);
        }
    }

    #[inline(never)]
    fn handle_boot_slot_set(
        key: &[u8; 32],
        writable: bool,
        uart: &Uart1Ready,
        tick: &MillisecondTick,
        rx: &mut [u8; RESPONSE_LEN],
    ) -> Option<BootSlotStatus> {
        let (frame, _) = rx.split_first_chunk::<BOOT_SLOT_SET_LEN>()?;
        let req = decode_boot_slot_set(frame)?;
        let candidates = inspect_slots(key, flash_slots());
        let valid_mask = valid_slot_mask(candidates);
        let status = match req.slot_id() {
            Some(slot) if slot_is_valid(candidates, slot) => {
                if !writable {
                    BootSlotStatus::WriteProtected
                } else if write_boot_pref(slot) {
                    BootSlotStatus::Ok
                } else {
                    BootSlotStatus::WriteFailed
                }
            }
            _ => BootSlotStatus::InvalidSlot,
        };
        let ack = BootSlotAck {
            slot: req.slot,
            seq: req.seq,
            status,
            valid_mask,
        };
        if let Some((out, _)) = rx.split_first_chunk_mut::<BOOT_SLOT_ACK_LEN>() {
            ack.encode_into(out);
            emit_repeat(uart, tick, out);
        }
        Some(status)
    }

    #[inline(never)]
    fn maintenance(
        mut flash: Option<&mut OtaFlash>,
        writable: bool,
        uart: &Uart1Ready,
        tick: &MillisecondTick,
        initial_polls: u16,
        protected_slot: Option<SlotId>,
    ) -> MaintenanceOutcome {
        let key = &[0u8; 32];
        let Some(mut session) = Transfer::start_with_protected(key, flash_slots(), protected_slot)
        else {
            return MaintenanceOutcome::None;
        };
        let mut rx = [0; RESPONSE_LEN];
        let mut limit = initial_polls;
        let mut count = 0u16;
        while count < limit {
            set_led(count & 1 == 0);
            let Some((req, _)) = rx.split_first_chunk_mut::<REQUEST_LEN>() else {
                return MaintenanceOutcome::None;
            };
            session.request_into(req);
            drain_rx(uart);
            if !write_bytes_timeout(uart, tick, req, TX_TIMEOUT_MS) {
                return MaintenanceOutcome::None;
            }
            count += 1;
            match receive_short_frame(uart, tick, &mut rx, POLL_TIMEOUT_MS) {
                Some(BOOT_SLOT_SET_LEN) => {
                    match handle_boot_slot_set(key, writable, uart, tick, &mut rx) {
                        Some(BootSlotStatus::Ok) => return MaintenanceOutcome::BootSlotSelected,
                        Some(BootSlotStatus::WriteFailed) => return MaintenanceOutcome::None,
                        Some(BootSlotStatus::InvalidSlot | BootSlotStatus::WriteProtected)
                        | None => {
                            continue;
                        }
                    }
                }
                Some(RESPONSE_LEN) => {}
                _ => continue,
            }
            let Some(flash_mut) = flash.as_deref_mut() else {
                return MaintenanceOutcome::None;
            };
            match session.accept_in_place(key, flash_mut, &mut rx) {
                Step::Next => limit = MAINTENANCE_MAX_POLLS,
                Step::Retry => (),
                Step::Failed => return MaintenanceOutcome::None,
                Step::Installed(confirm) => {
                    if let Some((frame, _)) = rx.split_first_chunk_mut::<CONFIRM_LEN>() {
                        confirm.encode_into(frame);
                        emit_repeat(uart, tick, frame);
                    }
                    return MaintenanceOutcome::Installed;
                }
            }
        }
        MaintenanceOutcome::None
    }

    fn loader_main() -> ! {
        // SAFETY: cold-boot entry point before `GPIOx_LCKR` has been locked.
        let mut gpio = unsafe { UnlockedGpio::take() };
        let (cause, periph) = init_loader_hardware(&mut gpio);
        // SAFETY: `lcm.ld` reserves disjoint ROM/SRAM `.ramcode` regions.
        let ramcode = unsafe { flash::copy_ramcode() };
        let writable = cfg!(feature = "bench-ota") || flash::wrpr() == LOADER_PROTECTED;
        let mut ota_flash = OtaFlash::try_new(ramcode);

        let key = &[0u8; 32];
        let mut held = 0u16;
        while button_pressed() && held < MAINTENANCE_HOLD_MS {
            if held >= FALLBACK_HOLD_MIN_MS {
                // Fast green blink signals release here to boot the older slot.
                set_led(held & FALLBACK_BLINK_MASK == 0);
            }
            // Use the rollover counter (not `wait_ms_at_least`) inside the 1 ms
            // button-hold loop so each iteration spans one interval (~1 ms) rather
            // than draining + re-syncing every millisecond (~1.5-2 ms/iter).
            periph.tick.wait_ms_ticks(1);
            held += 1;
        }

        let selection = if held == MAINTENANCE_HOLD_MS {
            BootSelection::Maintenance
        } else if cause.is_watchdog() || (FALLBACK_HOLD_MIN_MS..MAINTENANCE_HOLD_MS).contains(&held)
        {
            BootSelection::Fallback
        } else {
            BootSelection::Primary
        };
        // Watchdog-fallback protection is keyed off the immediate `IWDG` reset
        // cause. EEPROM holds only an explicit one-boot slot preference written
        // by this loader during maintenance and consumed on the next normal boot.
        let (prefer_fallback, consume_one_boot) = match selection {
            BootSelection::Maintenance => {
                let protected_slot = cause
                    .is_watchdog()
                    .then(|| {
                        inspect_slots(key, flash_slots())
                            .fallback()
                            .map(|slot| slot.id())
                    })
                    .flatten();
                set_led(true);
                while button_pressed() {
                    hk32f030m::cortex_m::asm::nop();
                }
                let outcome = maintenance(
                    ota_flash.as_mut(),
                    writable,
                    &periph.uart1,
                    &periph.tick,
                    MAINTENANCE_MAX_POLLS,
                    protected_slot,
                );
                match outcome {
                    MaintenanceOutcome::Installed => {
                        if writable {
                            let _ = clear_boot_pref();
                        }
                        (false, false)
                    }
                    MaintenanceOutcome::BootSlotSelected => (false, true),
                    MaintenanceOutcome::None => {
                        if protected_slot.is_some() {
                            (true, false)
                        } else {
                            (false, true)
                        }
                    }
                }
            }
            BootSelection::Fallback => (true, false),
            BootSelection::Primary => {
                if cfg!(feature = "bench-ota") {
                    // Brief bench-only boot poll window (~3 s) so an armed BLE bridge
                    // can deliver an update or boot-slot change after reset without holding PC3.
                    let outcome = maintenance(
                        ota_flash.as_mut(),
                        writable,
                        &periph.uart1,
                        &periph.tick,
                        BENCH_BOOT_POLLS,
                        None,
                    );
                    if outcome == MaintenanceOutcome::Installed {
                        if writable {
                            let _ = clear_boot_pref();
                        }
                        (false, false)
                    } else {
                        (false, true)
                    }
                } else {
                    (false, true)
                }
            }
        };

        let one_boot = if consume_one_boot && writable {
            read_boot_pref().filter(|_| clear_boot_pref())
        } else {
            None
        };

        // Always re-read flash after maintenance rather than reusing a pre-maintenance scan.
        let target = select_boot_target(key, prefer_fallback, one_boot);
        // Freeze GPIOA/GPIOB pin modes (and attempt C/D where supported) until reset.
        // Fail closed to `power_off()` if `GPIOA`/`GPIOB` fail `LCKK` verification.
        if let Some((slot, arm_watchdog, locked)) = target.and_then(|(slot, arm_watchdog)| {
            gpio.lock_all_ports()
                .ok()
                .map(|locked| (slot, arm_watchdog, locked))
        }) {
            boot_slot(locked, slot, arm_watchdog);
        }
        power_off(&periph.pwm)
    }

    #[inline(never)]
    fn select_boot_target(
        key: &[u8; 32],
        prefer_fallback: bool,
        one_boot: Option<SlotId>,
    ) -> Option<(SlotId, bool)> {
        match inspect_slots(key, flash_slots()) {
            BootCandidates::Two { fallback, .. } if prefer_fallback => Some((fallback.id(), false)),
            BootCandidates::Two { primary, fallback } => {
                if one_boot == Some(fallback.id()) {
                    Some((fallback.id(), false))
                } else {
                    Some((primary.id(), true))
                }
            }
            BootCandidates::One(primary) => Some((primary.id(), false)),
            BootCandidates::Empty => None,
        }
    }
}
