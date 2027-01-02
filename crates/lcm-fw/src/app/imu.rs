//! Freshness-tracked IMU orientation.

use core::num::NonZeroU8;

use lcm_core::imu::ImuFlags;

pub(super) const IMU_STALE_MISSES: u8 = 4;
const IMU_PREV_SIDE_ROLL: u8 = 1 << 3;

const _: () = assert!(IMU_STALE_MISSES >= 2);

/// Two consecutive valid side-roll samples set the side-roll flag.
/// All flags expire after `IMU_STALE_MISSES` missed polls.
pub(super) struct ImuTracker {
    flags: u8,
    /// Remaining missed IMU slots before flags expire.
    fresh_left: Option<NonZeroU8>,
}

/// Orientation published by the tracker after side-roll confirmation.
#[derive(Clone, Copy)]
pub(super) struct ImuOrientation(u8);

impl ImuOrientation {
    pub(super) const MASK: u8 = ImuFlags::LIFTED | ImuFlags::SIDE_ROLL | ImuFlags::ROLL_NEGATIVE;

    #[inline(always)]
    pub(super) const fn bits(self) -> u8 {
        self.0
    }
}

const _: () = assert!(core::mem::size_of::<ImuTracker>() == 2);

impl ImuTracker {
    pub(super) const fn new() -> Self {
        Self {
            flags: 0,
            fresh_left: None,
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

    /// Return orientation without the tracker's side-roll history bit.
    #[inline(always)]
    pub(super) const fn orientation(&self) -> ImuOrientation {
        ImuOrientation(self.flags & ImuOrientation::MASK)
    }

    #[inline(always)]
    pub(super) fn observe(&mut self, flags: Option<ImuFlags>) {
        if let Some(decoded) = flags {
            self.fresh_left = NonZeroU8::new(IMU_STALE_MISSES);
            let mut next = decoded.bits() & (ImuFlags::LIFTED | ImuFlags::ROLL_NEGATIVE);
            if decoded.is_side_roll() {
                next |= IMU_PREV_SIDE_ROLL;
                if self.flags & IMU_PREV_SIDE_ROLL != 0 {
                    next |= ImuFlags::SIDE_ROLL;
                }
            }
            self.flags = next;
        } else if let Some(left) = self.fresh_left {
            self.fresh_left = NonZeroU8::new(left.get() - 1);
            if self.fresh_left.is_none() {
                self.flags = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests;
