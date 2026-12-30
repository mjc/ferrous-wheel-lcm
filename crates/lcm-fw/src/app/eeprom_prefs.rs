//! Mirrored preference records.

use hk32f030m::EepromRegion;
use lcm_core::prefs::{PREFS_BYTES, Preferences};

use super::Platform;

pub(super) const MAX_WRITE_ATTEMPTS: u8 = 3;
type Record = EepromRegion<PREFS_BYTES>;
const PRIMARY: Record = Record::try_new(0).unwrap();
const BACKUP: Record = Record::try_new(64).unwrap();

pub(super) struct PrefsStore {
    pub(super) prefs: Preferences,
    // Write the less trusted copy first. Only flip after a verified write.
    primary_first: bool,
    attempts_left: u8,
}

const _: () = {
    assert!(PRIMARY.range().end <= BACKUP.range().start);
    assert!(core::mem::size_of::<PrefsStore>() <= core::mem::size_of::<Preferences>() + 4);
};

impl PrefsStore {
    pub(super) const fn blank() -> Self {
        Self {
            prefs: Preferences::blank(),
            primary_first: false,
            attempts_left: 0,
        }
    }

    #[inline(never)]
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
    }

    #[inline(never)]
    pub(super) fn flush(&mut self, platform: &mut impl Platform) {
        let Some(remaining) = self.attempts_left.checked_sub(1) else {
            return;
        };
        self.attempts_left = match self.write_copies(platform) {
            Ok(()) => 0,
            Err(_) => remaining,
        };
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
