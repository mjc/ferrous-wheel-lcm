//! Mirrored preference records and the optional battery curve.

use hk32f030m::EepromRegion;
use lcm_core::battery::CustomCurve;
use lcm_core::prefs::{PREFS_BYTES, Preferences};

use super::Platform;

pub(super) const MAX_WRITE_ATTEMPTS: u8 = 3;
type Record = EepromRegion<PREFS_BYTES>;
const PRIMARY: Record = Record::try_new(0).unwrap();
const BACKUP: Record = Record::try_new(64).unwrap();
const CURVE: EepromRegion<{ CustomCurve::SERIALIZED_LEN }> = EepromRegion::try_new(128).unwrap();

const _: () = {
    assert!(PRIMARY.range().end <= BACKUP.range().start);
    assert!(BACKUP.range().end <= CURVE.range().start);
};

pub(super) struct PrefsStore {
    pub(super) prefs: Preferences,
    // Write the less trusted copy first. Only change order after a verified write.
    order: [Record; 2],
    attempts_left: u8,
}

impl PrefsStore {
    pub(super) fn load(platform: &mut impl Platform) -> (Self, Option<CustomCurve>) {
        let mut read = |region| {
            platform
                .read_eeprom(region)
                .as_ref()
                .and_then(Preferences::decode)
        };
        let (prefs, order) = match read(PRIMARY) {
            Some(prefs) => (prefs, [BACKUP, PRIMARY]),
            None => match read(BACKUP) {
                Some(prefs) => (prefs, [PRIMARY, BACKUP]),
                None => (Preferences::defaults(), [BACKUP, PRIMARY]),
            },
        };
        let curve = platform
            .read_eeprom(CURVE)
            .as_ref()
            .and_then(CustomCurve::decode);
        (
            Self {
                prefs,
                order,
                attempts_left: 0,
            },
            curve,
        )
    }

    pub(super) fn mark_dirty(&mut self) {
        self.attempts_left = MAX_WRITE_ATTEMPTS;
    }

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
        let mut raw = [0; PREFS_BYTES];
        self.prefs.encode_into(&mut raw);
        let [first, second] = self.order;
        platform.write_eeprom(first, &raw)?;
        self.order = [second, first];
        platform.write_eeprom(second, &raw)
    }
}
