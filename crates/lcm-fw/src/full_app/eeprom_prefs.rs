//! Mirrored EEPROM persistence for lighting preferences with bounded retries.

use core::num::NonZeroU8;

use lcm_core::battery::CustomCurve;
use lcm_core::prefs::{PREFS_BYTES, Preferences};

use super::FullPlatform;

pub(super) const MAX_EEPROM_RETRIES: NonZeroU8 = NonZeroU8::new(3).unwrap();
pub(super) const PREFS_PRIMARY_OFFSET: u16 = 0;
pub(super) const PREFS_BACKUP_OFFSET: u16 = 64;
pub(super) const CURVE_EEPROM_OFFSET: u16 = 128;

const _: () = {
    assert!(PREFS_BYTES == 16);
    assert!(PREFS_BACKUP_OFFSET == 64);
    assert!(CURVE_EEPROM_OFFSET == 128);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrefsSlot {
    Primary,
    Backup,
}

impl PrefsSlot {
    const fn offset(self) -> u16 {
        match self {
            Self::Primary => PREFS_PRIMARY_OFFSET,
            Self::Backup => PREFS_BACKUP_OFFSET,
        }
    }

    const fn other(self) -> Self {
        match self {
            Self::Primary => Self::Backup,
            Self::Backup => Self::Primary,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncState {
    Clean,
    Dirty { remaining: NonZeroU8 },
}

/// Manages validated preferences across two mirrored EEPROM slots so a mid-write
/// power cut always leaves the previously valid copy intact.
pub(super) struct PrefsStore {
    pub(super) prefs: Preferences,
    active: PrefsSlot,
    sync: SyncState,
}

impl PrefsStore {
    /// Load preferences from the primary or backup EEPROM mirror, falling back to defaults.
    pub(super) fn load<P: FullPlatform>(platform: &mut P) -> (Self, Option<CustomCurve>) {
        let mut raw = [0xff; PREFS_BYTES];
        let primary = if platform.read_eeprom(PREFS_PRIMARY_OFFSET, &mut raw) {
            Preferences::decode(&raw)
        } else {
            None
        };
        let (prefs, active) = match primary {
            Some(p) => (p, PrefsSlot::Primary),
            None => {
                raw = [0xff; PREFS_BYTES];
                if platform.read_eeprom(PREFS_BACKUP_OFFSET, &mut raw) {
                    match Preferences::decode(&raw) {
                        Some(p) => (p, PrefsSlot::Backup),
                        None => (Preferences::defaults(), PrefsSlot::Primary),
                    }
                } else {
                    (Preferences::defaults(), PrefsSlot::Primary)
                }
            }
        };
        let mut curve_raw = [0xff; CustomCurve::SERIALIZED_LEN];
        let curve = if platform.read_eeprom(CURVE_EEPROM_OFFSET, &mut curve_raw) {
            CustomCurve::decode(&curve_raw)
        } else {
            None
        };
        (
            Self {
                prefs,
                active,
                sync: SyncState::Clean,
            },
            curve,
        )
    }

    /// Schedule up to `MAX_EEPROM_RETRIES` mirrored persistence attempts.
    pub(super) fn mark_dirty(&mut self) {
        self.sync = SyncState::Dirty {
            remaining: MAX_EEPROM_RETRIES,
        };
    }

    /// Flush dirty preferences to the inactive mirror first, then mirror to the other slot.
    pub(super) fn flush<P: FullPlatform>(&mut self, platform: &mut P) {
        let SyncState::Dirty { remaining } = self.sync else {
            return;
        };
        let mut raw = [0; PREFS_BYTES];
        self.prefs.encode_into(&mut raw);
        let secondary = self.active.other();
        let committed = if platform.write_eeprom(secondary.offset(), &raw) {
            self.active = secondary;
            platform.write_eeprom(secondary.other().offset(), &raw)
        } else {
            false
        };
        self.sync = if committed {
            SyncState::Clean
        } else {
            match NonZeroU8::new(remaining.get() - 1) {
                Some(next) => SyncState::Dirty { remaining: next },
                None => SyncState::Clean,
            }
        };
    }
}
