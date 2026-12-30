//! HK32F030M Independent Watchdog (`IWDG`) driver.

use super::mmio::write;
use crate::regs::{IWDG_KEY_RELOAD, IWDG_KR};
pub use crate::regs::{IwdgPrescaler, IwdgReload};

/// Software-controlled HK32F030M Independent Watchdog.
///
/// Never touches Option Bytes (`IWDG_SW` remains software-controlled).
#[derive(Clone, Copy, Debug, Default)]
pub struct Watchdog;

impl Watchdog {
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
