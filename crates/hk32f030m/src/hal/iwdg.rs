//! HK32F030M Independent Watchdog (`IWDG`) driver.

use super::mmio::{read, write};
use crate::regs::{
    IWDG_BASE, IWDG_KEY_RELOAD, IWDG_KEY_START, IWDG_KEY_UNLOCK, IWDG_KR, IWDG_SR_ADDR, iwdg,
};
pub use crate::regs::{IwdgPrescaler, IwdgReload};

/// Software-controlled HK32F030M Independent Watchdog.
///
/// Never touches Option Bytes (`IWDG_SW` remains software-controlled).
#[derive(Clone, Copy, Debug, Default)]
pub struct Watchdog;

impl Watchdog {
    /// Start (or reconfigure) software `IWDG` following RM §§16.2.1/16.3.4:
    /// `START` -> `UNLOCK` -> `PR`/`RLR` -> wait for `IWDG_SR` clear -> `RELOAD`.
    ///
    /// Safe to call from both `lcm-bootloader` and `lcm-bl-updater`; never
    /// touches Option Bytes (`IWDG_SW` remains software-controlled).
    #[expect(
        clippy::inline_always,
        reason = "single-use loader helper avoids call overhead and keeps flash within budget"
    )]
    #[inline(always)]
    pub fn start(prescaler: IwdgPrescaler, reload: IwdgReload) {
        const {
            assert!(IWDG_KEY_UNLOCK == IWDG_KEY_RELOAD >> 1);
        }
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "atomic RM §§16.2.1/16.3.4 IWDG start sequence"
        )]
        // SAFETY: `IWDG` register sequence matches RM §§16.2.1/16.3.4. Deriving
        // `IWDG_KEY_UNLOCK` as `reload_key >> 1` avoids one literal-pool entry.
        unsafe {
            let reload_key = IWDG_KEY_RELOAD;
            write(IWDG_KR, IWDG_KEY_START);
            write(IWDG_KR, reload_key >> 1);
            write(IWDG_BASE + iwdg::PR, prescaler.raw());
            write(IWDG_BASE + iwdg::RLR, reload.raw());
            while read(IWDG_SR_ADDR) & (iwdg::SR_PVU | iwdg::SR_RVU) != 0 {}
            write(IWDG_KR, reload_key);
        }
    }

    /// Reload ("pet") the watchdog counter (`IWDG_KR = 0xAAAA`).
    ///
    /// Harmless no-op if the loader did not arm `IWDG` for this boot.
    #[inline]
    pub fn pet() {
        // SAFETY: `IWDG_KR = 0xAAAA` is the sole watchdog write permitted in apps.
        unsafe {
            write(IWDG_KR, IWDG_KEY_RELOAD);
        }
    }
}
