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
struct SaveState(u8);

impl SaveState {
    // Reserve 0 for clean and 1 for exhausted. Each failed attempt steps
    // down one count, including the transition to exhausted.
    const CLEAN: Self = Self(0);
    const FAILED: Self = Self(1);
    const PENDING: Self = Self(Self::FAILED.0 + MAX_WRITE_ATTEMPTS);

    const fn kind(self) -> SaveKind {
        match self.0 {
            0 => SaveKind::Clean,
            1 => SaveKind::Failed,
            value => match NonZeroU8::new(value) {
                Some(attempts) => SaveKind::Pending(attempts),
                None => SaveKind::Clean,
            },
        }
    }

    const fn after_failure(self) -> Self {
        match self.kind() {
            SaveKind::Clean => Self::CLEAN,
            SaveKind::Failed => Self::FAILED,
            SaveKind::Pending(attempts) => Self(attempts.get() - 1),
        }
    }

    const fn pending(self) -> bool {
        match self.kind() {
            SaveKind::Pending(_) => true,
            SaveKind::Clean | SaveKind::Failed => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveKind {
    Clean,
    Failed,
    Pending(NonZeroU8),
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
    assert!(core::mem::size_of::<PrefsStore>() <= core::mem::size_of::<Preferences>() + 3);
};

impl PrefsStore {
    pub(super) const fn blank() -> Self {
        Self {
            prefs: Preferences::blank(),
            primary_first: false,
            save: SaveState::CLEAN,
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
        self.save != SaveState::CLEAN
    }

    pub(super) fn mark_dirty(&mut self) {
        self.save = SaveState::PENDING;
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
        if !self.save.pending() {
            return !self.is_dirty();
        }
        self.save = match self.write_copies(platform) {
            Ok(()) => SaveState::CLEAN,
            Err(_) => {
                self.debounce_20ms = EEPROM_DEBOUNCE_20MS;
                self.save.after_failure()
            }
        };
        !self.is_dirty()
    }

    /// Signal the final failed attempt exactly once, even if the loop keeps running.
    #[inline(always)]
    pub(super) fn flush(&mut self, platform: &mut impl Platform) -> bool {
        if self.save.pending() {
            self.flush_now(platform);
            return self.save == SaveState::FAILED;
        }
        false
    }

    /// Retry immediately up to the remaining `MAX_WRITE_ATTEMPTS` budget before
    /// shutdown or OTA reset, when the foreground loop will not run again.
    ///
    /// Each `write_eeprom` attempt pets the watchdog inside `eeprom::wait_ready`.
    /// Returns `true` when clean or persisted, and `false` once retries are exhausted.
    #[inline(never)]
    pub(super) fn flush_all(&mut self, platform: &mut impl Platform) -> bool {
        while self.save.pending() {
            if self.flush_now(platform) {
                return true;
            }
        }
        !self.is_dirty()
    }

    fn write_copies<P: Platform>(&mut self, platform: &mut P) -> Result<(), P::WriteError> {
        let mut raw = [0u8; PREFS_BYTES];
        self.prefs.encode_into(&mut raw);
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
