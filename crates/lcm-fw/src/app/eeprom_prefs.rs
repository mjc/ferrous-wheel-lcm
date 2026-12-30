//! Mirrored preference records with 2-second debounced persistence.

use hk32f030m::EepromRegion;
use lcm_core::prefs::{PREFS_BYTES, Preferences};

use super::Platform;

pub(super) const MAX_WRITE_ATTEMPTS: u8 = 3;
/// Debounce delay in 20 ms ticks (`100 * 20 ms = 2,000 ms`) before flushing edits.
pub(super) const EEPROM_DEBOUNCE_20MS: u8 = 100;

type Record = EepromRegion<PREFS_BYTES>;
const PRIMARY: Record = Record::try_new(0).unwrap();
const BACKUP: Record = Record::try_new(64).unwrap();

pub(super) struct PrefsStore {
    pub(super) prefs: Preferences,
    // Write the less trusted copy first. Only flip after a verified write.
    primary_first: bool,
    attempts_left: u8,
    debounce_20ms: u8,
}

const _: () = {
    assert!(PRIMARY.range().end <= BACKUP.range().start);
    assert!(EEPROM_DEBOUNCE_20MS == 100);
    assert!(core::mem::size_of::<PrefsStore>() <= core::mem::size_of::<Preferences>() + 4);
};

impl PrefsStore {
    pub(super) const fn blank() -> Self {
        Self {
            prefs: Preferences::blank(),
            primary_first: false,
            attempts_left: 0,
            debounce_20ms: 0,
        }
    }

    pub(super) fn load_into(&mut self, platform: &mut impl Platform) {
        let mut raw = [0u8; PREFS_BYTES];
        self.primary_first = false;
        loop {
            let record = if self.primary_first { BACKUP } else { PRIMARY };
            if platform.read_eeprom_into(record, &mut raw) && self.prefs.decode_into(&raw) {
                return;
            }
            if self.primary_first {
                self.primary_first = false;
                self.prefs.reset_to_defaults(0);
                return;
            }
            self.primary_first = true;
        }
    }

    #[cfg(test)]
    pub(super) fn load(platform: &mut impl Platform) -> Self {
        let mut store = Self::blank();
        store.load_into(platform);
        store
    }

    pub(super) fn mark_dirty(&mut self) {
        self.attempts_left = MAX_WRITE_ATTEMPTS;
        self.debounce_20ms = EEPROM_DEBOUNCE_20MS;
    }

    #[inline(always)]
    pub(super) fn tick_debounce_20ms(&mut self, steps: u8) {
        self.debounce_20ms = self.debounce_20ms.saturating_sub(steps);
    }

    /// Flush only after the 2-second edit debounce window has elapsed.
    ///
    /// Returns `true` when the final retry just failed.
    #[inline(always)]
    pub(super) fn flush_debounced(&mut self, platform: &mut impl Platform) -> bool {
        if self.debounce_20ms == 0 {
            self.flush(platform)
        } else {
            false
        }
    }

    /// Flush immediately, bypassing the debounce window (shutdown, OTA, and tests).
    ///
    /// Returns `true` when the final retry just failed.
    #[inline(never)]
    pub(super) fn flush(&mut self, platform: &mut impl Platform) -> bool {
        self.debounce_20ms = 0;
        let Some(remaining) = self.attempts_left.checked_sub(1) else {
            return false;
        };
        match self.write_copies(platform) {
            Ok(()) => {
                self.attempts_left = 0;
                false
            }
            Err(_) => {
                self.attempts_left = remaining;
                remaining == 0
            }
        }
    }

    fn write_copies<P: Platform>(&mut self, platform: &mut P) -> Result<(), P::WriteError> {
        let raw = self.prefs.encode();
        let (first, second) = if self.primary_first {
            (PRIMARY, BACKUP)
        } else {
            (BACKUP, PRIMARY)
        };
        platform.write_eeprom(first, &raw)?;
        self.primary_first = !self.primary_first;
        platform.write_eeprom(second, &raw)
    }
}
