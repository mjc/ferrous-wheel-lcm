//! Select a boot entry or install an update, committing the manifest last.
use super::{
    ResetFlags, button,
    frame::{WorkBuf, init_work_ff},
    led, manifest,
    transport::{ExchangeOutcome, exchange},
};
use hk32f030m::hal::{
    flash::{self, FlashPage, FlashProgramResult, RamcodeReady},
    time::MillisecondTick,
    usart::Uart1Ready,
};
use lcm_protocol::update::{
    APP_WRITABLE_MASK, BOOTLOADER_WRPR_MASK, BodyPage, DONE_PAGE_INDEX, MANIFEST_PAGE_INDEX,
    PageIndex,
};

const MAINTENANCE_POLLS: u32 = 600;
const RECOVERY_POLLS: u32 = 20;
const CONFIRM_COUNT: u32 = 3;

mod ramcode {
    hk32f030m::flash_ramcode!();
}

#[inline(never)]
fn replace_page(ramcode: &RamcodeReady, page: PageIndex, data: &FlashPage) -> bool {
    #[expect(unsafe_code, reason = "invoke .ramcode page writer with IRQs disabled")]
    // SAFETY: `PageIndex` maps only to application pages; RAMcode is resident
    // and interrupts remain masked throughout the bootloader.
    match unsafe {
        ramcode::program_and_verify_main_page(ramcode, page.flash_page(), data.as_halfwords())
    } {
        FlashProgramResult::Ok => true,
        FlashProgramResult::RefusedBeforeErase | FlashProgramResult::FailedAfterErase => false,
    }
}

#[inline(always)]
pub(super) fn maintenance(
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    reset_flags: ResetFlags,
) -> Option<manifest::VerifiedEntry> {
    let mut poll_budget = if !reset_flags.is_cold_boot() {
        RECOVERY_POLLS
    } else {
        0
    };
    if button::recovery_requested(tick) {
        led(true);
        button::wait_for_release(tick);
        poll_budget = MAINTENANCE_POLLS;
    }
    let installed = manifest::installed();
    let initial = installed.as_ref().map(|app| app.entry);
    // Only refuse to boot (and power off on recovery timeout) when flash holds NO valid app.
    // On an IWDG reset with a valid app, offer a brief recovery window so an armed bridge can
    // recover a crash-looping app, then boot the valid app instead of dropping PA2.
    const {
        assert!(APP_WRITABLE_MASK == !0x0f);
    }
    if (!flash::wrpr()) >> 4 != 0 {
        return initial;
    }
    if initial.is_none() {
        poll_budget = MAINTENANCE_POLLS;
    } else if poll_budget == 0 {
        return initial;
    }
    led(true);
    // Only maintenance polls can need the flash writer.
    #[expect(unsafe_code, reason = "copy .ramcode once into reserved SRAM")]
    // SAFETY: this is the sole copy during reset, before any flash write.
    // IRQs are masked and the linker reserves the low 256 bytes of SRAM
    // separately from the stack. The source lies in readable main flash.
    let ramcode = unsafe { flash::copy_ramcode() };

    let mut storage = core::mem::MaybeUninit::<WorkBuf>::uninit();
    let work = init_work_ff(&mut storage);
    let current_version = installed.map_or(0, |app| app.version.get());

    // A timeout can still boot the installed app until its manifest is erased.
    let mut remaining = poll_budget;
    loop {
        match exchange(
            uart,
            tick,
            &mut work.rx0,
            MANIFEST_PAGE_INDEX,
            current_version,
            &mut remaining,
        ) {
            ExchangeOutcome::Exhausted => return initial,
            ExchangeOutcome::Verified => match manifest::target(work.rx0.data()) {
                None => continue,
                Some(manifest::UpdateTarget::Bootloader)
                    if flash::wrpr() & BOOTLOADER_WRPR_MASK != BOOTLOADER_WRPR_MASK =>
                {
                    // Keep the working app when Slot A cannot be updated.
                    return initial;
                }
                Some(_) => break,
            },
            ExchangeOutcome::Retry => {}
        }
    }

    // Phase 2: invalidate flash manifest page BEFORE programming body page 0.
    // `work.rx1.data()` is still all `0xff`; `work.rx0` keeps the manifest without copying.
    if !replace_page(&ramcode, PageIndex::MANIFEST, work.rx1.data()) {
        return None;
    }
    let transfer_version = work.rx0.rawver();
    remaining = MAINTENANCE_POLLS;
    let mut page = BodyPage::FIRST;
    loop {
        match exchange(
            uart,
            tick,
            &mut work.rx1,
            page.as_u8(),
            transfer_version,
            &mut remaining,
        ) {
            ExchangeOutcome::Exhausted => return None,
            ExchangeOutcome::Retry => continue,
            ExchangeOutcome::Verified if work.rx1.rawver() != transfer_version => continue,
            ExchangeOutcome::Verified => {}
        }
        if !replace_page(&ramcode, page.as_page_index(), work.rx1.data()) {
            return None;
        }
        let Some(next) = page.next() else { break };
        page = next;
    }

    // Verify full body CRC-16 and entry address BEFORE committing manifest page.
    let header = work.rx0.data();
    let installed = manifest::verify(header)?;
    if !replace_page(&ramcode, PageIndex::MANIFEST, header) {
        return None;
    }

    // Phase 3: transmit 3x CONFIRM frames spaced by >= 10 ms.
    remaining = CONFIRM_COUNT;
    while exchange(
        uart,
        tick,
        &mut work.rx1,
        DONE_PAGE_INDEX,
        installed.version.get(),
        &mut remaining,
    ) != ExchangeOutcome::Exhausted
    {}
    Some(installed.entry)
}
