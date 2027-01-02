//! Immutable Stage-0 micro-shim for HK32F030M (pages 0..2, `0x0800_0000..0x0800_0100`).
//!
//! On warm resets (`RCC_CSR` high nibble), immediately latches `PA2` HIGH before
//! running FNV-1a so the power rail cannot droop during OTA or watchdog resets
//! (flags are preserved for Stage-1 `lcm-bootloader`; cold boot is untouched).
//! Checks Stage-1 Slot A (`FWBL` at `0x0800_0100`) first; if Slot A is missing
//! or fails FNV-1a, checks fallback Slot B (`FWB2` at `0x0800_0800`). Never
//! erases or programs flash.
#![deny(unsafe_code)]
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
mod target {
    use lcm_fw::board;
    use lcm_protocol::update::SHIM_MARKER;

    use slot::BootCandidate;

    hk32f030m::boot_shim_image!(marker = SHIM_MARKER, entry = shim_main);

    mod slot {
        use hk32f030m::hal::{flash, system};
        use lcm_protocol::update::{
            BL_HEADER_LEN, ResidentBootloader, StagedUpdater, verify_bl_slot_aligned,
        };

        /// Stage-1 Thumb entry address, constructible only by validating a
        /// [`BootCandidate`] in main flash.
        pub(super) struct VerifiedEntry(u32);

        impl VerifiedEntry {
            #[inline(always)]
            pub(super) fn boot(self) -> ! {
                #[expect(unsafe_code, reason = "jump to validated Stage-1 Thumb entry")]
                // SAFETY: `VerifiedEntry` is constructed only after `verify_bl_slot_aligned`
                // validates magic, length, odd Thumb `entry_pc`, and FNV-1a over the slot's
                // main-flash range; `Reset` is stackless so `SP == INITIAL_MSP`, `SPSEL == 0`,
                // and no interrupts are enabled.
                unsafe {
                    system::branch_entry(self.0)
                }
            }
        }

        #[derive(Clone, Copy)]
        pub(super) struct BootCandidate {
            header: &'static [u32; BL_HEADER_LEN / 4],
            image: &'static [u8],
            magic: [u8; 4],
        }

        impl BootCandidate {
            #[inline(always)]
            fn resident() -> Self {
                Self {
                    header: flash::main_flash_words::<
                        { ResidentBootloader::BASE },
                        { BL_HEADER_LEN / 4 },
                    >(),
                    image: flash::main_flash::<
                        { ResidentBootloader::BASE },
                        { ResidentBootloader::CAPACITY },
                    >(),
                    magic: *ResidentBootloader::MAGIC,
                }
            }

            #[inline(always)]
            fn updater() -> Self {
                Self {
                    header: flash::main_flash_words::<{ StagedUpdater::BASE }, { BL_HEADER_LEN / 4 }>(
                    ),
                    image: flash::main_flash::<{ StagedUpdater::BASE }, { StagedUpdater::CAPACITY }>(
                    ),
                    magic: *StagedUpdater::MAGIC,
                }
            }

            #[inline(always)]
            fn base(self) -> u32 {
                // Recover the flash base from the slice pointer so LLVM reuses
                // the pointer register instead of carrying a duplicate address.
                u32::from_ne_bytes(self.image.as_ptr().addr().to_ne_bytes())
            }

            #[inline(always)]
            fn fallback(self) -> Option<Self> {
                (self.base() == ResidentBootloader::BASE).then(Self::updater)
            }

            #[inline(always)]
            pub(super) fn select() -> VerifiedEntry {
                let mut slot = Self::resident();
                loop {
                    if let Some(entry) = slot.verified_entry() {
                        return entry;
                    }
                    let Some(next) = slot.fallback() else {
                        system::halt()
                    };
                    slot = next;
                }
            }

            #[inline(always)]
            pub(super) fn verified_entry(self) -> Option<VerifiedEntry> {
                verify_bl_slot_aligned(
                    self.header,
                    self.image,
                    &self.magic,
                    self.base(),
                    self.image.len(),
                )
                .map(VerifiedEntry)
            }
        }
    }

    #[inline(always)]
    fn shim_main() -> ! {
        board::retain_power_on_warm_reset();
        BootCandidate::select().boot()
    }
}
