//! Mirrored preference records with 2-second debounced persistence.

use core::num::NonZeroU8;
use hk32f030m::EepromRegion;
use lcm_core::prefs::{PREFS_BYTES, Preferences};

use super::Platform;

pub(super) const MAX_WRITE_ATTEMPTS: u8 = 3;
/// Debounce delay in 20 ms ticks (`100 * 20 ms = 2,000 ms`) before flushing edits.
pub(super) const EEPROM_DEBOUNCE_20MS: u8 = 100;

type Record = EepromRegion<PREFS_BYTES>;
const PRIMARY: Record = Record::try_new(0).unwrap();
const BACKUP: Record = Record::try_new(64).unwrap();

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveState {
    Clean,
    Pending(NonZeroU8),
    // Stop automatic retries without advertising the RAM value as saved.
    Failed,
}

pub(super) struct PrefsStore {
    pub(super) prefs: Preferences,
    // Write the less trusted copy first. Only flip after a verified write.
    primary_first: bool,
    save: SaveState,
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
            save: SaveState::Clean,
            debounce_20ms: 0,
        }
    }

    pub(super) fn load_into_with_buf(
        &mut self,
        platform: &mut impl Platform,
        raw: &mut [u8; PREFS_BYTES],
    ) {
        self.primary_first = false;
        loop {
            let record = if self.primary_first { BACKUP } else { PRIMARY };
            if platform.read_eeprom_into(record, raw) && self.prefs.decode_into(raw) {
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
    pub(super) fn load_into(&mut self, platform: &mut impl Platform) {
        let mut raw = [0u8; PREFS_BYTES];
        self.load_into_with_buf(platform, &mut raw);
    }

    #[cfg(test)]
    pub(super) fn load(platform: &mut impl Platform) -> Self {
        let mut store = Self::blank();
        store.load_into(platform);
        store
    }

    #[inline(always)]
    pub(super) fn is_dirty(&self) -> bool {
        self.save != SaveState::Clean
    }

    pub(super) fn mark_dirty(&mut self) {
        self.save = SaveState::Pending(const { NonZeroU8::new(MAX_WRITE_ATTEMPTS).unwrap() });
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

    /// Flush immediately and report whether mirrored EEPROM persistence succeeded.
    ///
    /// Returns `true` when clean or verified written, and `false` on write error.
    #[inline(never)]
    pub(super) fn flush_now(&mut self, platform: &mut impl Platform) -> bool {
        self.debounce_20ms = 0;
        let attempts = match self.save {
            SaveState::Clean => return true,
            SaveState::Failed => return false,
            SaveState::Pending(n) => n,
        };
        self.save = match self.write_copies(platform) {
            Ok(()) => SaveState::Clean,
            Err(_) => {
                self.debounce_20ms = EEPROM_DEBOUNCE_20MS;
                match NonZeroU8::new(attempts.get() - 1) {
                    Some(n) => SaveState::Pending(n),
                    None => SaveState::Failed,
                }
            }
        };
        !self.is_dirty()
    }

    /// Signal the final failed attempt exactly once, even if the loop keeps running.
    #[inline(always)]
    pub(super) fn flush(&mut self, platform: &mut impl Platform) -> bool {
        if let SaveState::Pending(_) = self.save {
            self.flush_now(platform);
            return self.save == SaveState::Failed;
        }
        false
    }

    fn write_copies<P: Platform>(&mut self, platform: &mut P) -> Result<(), P::WriteError> {
        let mut raw = [0u8; PREFS_BYTES];
        self.prefs.encode_into(&mut raw);
        let (first, second) = if self.primary_first {
            (PRIMARY, BACKUP)
        } else {
            (BACKUP, PRIMARY)
        };
        platform.write_eeprom_record(first, &raw)?;
        self.primary_first = !self.primary_first;
        platform.write_eeprom_record(second, &raw)
    }
}
