//! Freshness-tracked IMU orientation.

use lcm_core::imu::{ImuFlags, decode_imu_flags};

pub(super) const IMU_STALE_MISSES: u8 = 4;

const _: () = assert!(IMU_STALE_MISSES >= 2);

/// Uses a 2-sample side-roll dwell (`~2.4 s` at the 1.2 s interleaved IMU cadence).
/// `misses == IMU_STALE_MISSES` represents the initial/expired state with
/// `orientation` and all output flags cleared.
/// Previous-sample side-roll bit in `ImuTracker::flags` (2 consecutive ticks = 1 bit).
const IMU_PREV_SIDE_ROLL: u8 = 1 << 3;

/// 2-byte packed orientation tracker backed by IEEE-754 integer bit-range decoding.
pub(super) struct ImuTracker {
    /// Bit 0: lifted, bit 1: rolled_on_side, bit 2: roll_negative, bit 3: prev_side_roll.
    flags: u8,
    /// Remaining missed IMU slots before flags expire (`0` = stale/initial, all-zero).
    fresh_left: u8,
}

const _: () = assert!(core::mem::size_of::<ImuTracker>() == 2);

impl ImuTracker {
    pub(super) const fn new() -> Self {
        Self {
            flags: 0,
            fresh_left: 0,
        }
    }

    #[cfg(test)]
    pub(super) const fn lifted(&self) -> bool {
        self.flags & ImuFlags::LIFTED != 0
    }

    #[cfg(test)]
    pub(super) const fn rolled_on_side(&self) -> bool {
        self.flags & ImuFlags::SIDE_ROLL != 0
    }

    #[cfg(test)]
    pub(super) const fn roll_negative(&self) -> bool {
        self.flags & ImuFlags::ROLL_NEGATIVE != 0
    }

    /// Return the three orientation bits (`LIFTED | SIDE_ROLL | ROLL_NEGATIVE`)
    /// already aligned to bits `0..=2` of [`super::lighting::LightingInput::flags`].
    #[inline(always)]
    pub(super) const fn light_flags(&self) -> u8 {
        self.flags & (ImuFlags::LIFTED | ImuFlags::SIDE_ROLL | ImuFlags::ROLL_NEGATIVE)
    }

    #[inline(never)]
    pub(super) fn observe(&mut self, payload: Option<&[u8]>) {
        if let Some(decoded) = payload.and_then(decode_imu_flags) {
            self.fresh_left = IMU_STALE_MISSES;
            let mut next = decoded.bits() & (ImuFlags::LIFTED | ImuFlags::ROLL_NEGATIVE);
            if decoded.is_side_roll() {
                next |= IMU_PREV_SIDE_ROLL;
                if self.flags & IMU_PREV_SIDE_ROLL != 0 {
                    next |= ImuFlags::SIDE_ROLL;
                }
            }
            self.flags = next;
        } else if let Some(next) = self.fresh_left.checked_sub(1) {
            self.fresh_left = next;
            if next == 0 {
                self.flags = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests;
