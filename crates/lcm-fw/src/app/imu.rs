//! Freshness-tracked IMU orientation.

use core::num::NonZeroU8;

use lcm_core::imu::ImuFlags;

pub(super) const IMU_STALE_MISSES: u8 = 4;
const IMU_PREV_SIDE_ROLL: u8 = 1 << 3;

const _: () = assert!(IMU_STALE_MISSES >= 2);

/// Two consecutive valid side-roll samples set the side-roll flag.
/// All flags expire after `IMU_STALE_MISSES` missed polls.
pub(super) struct ImuTracker {
    flags: TrackerFlags,
    /// Remaining missed IMU slots before flags expire.
    fresh_left: Option<NonZeroU8>,
}

#[derive(Clone, Copy, Default)]
struct TrackerFlags(u8);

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

impl TrackerFlags {
    const PREVIOUS_SIDE_ROLL: u8 = IMU_PREV_SIDE_ROLL;

    const fn has(self, flag: u8) -> bool {
        self.0 & flag != 0
    }

    fn set(&mut self, flag: u8) {
        self.0 |= flag;
    }

    fn retain(&mut self, flags: u8) {
        self.0 &= flags;
    }
}

const _: () = assert!(core::mem::size_of::<ImuTracker>() == 2);

impl ImuTracker {
    pub(super) const fn new() -> Self {
        Self {
            flags: TrackerFlags(0),
            fresh_left: None,
        }
    }

    #[cfg(test)]
    pub(super) const fn lifted(&self) -> bool {
        self.flags.has(ImuFlags::LIFTED)
    }

    #[cfg(test)]
    pub(super) const fn rolled_on_side(&self) -> bool {
        self.flags.has(ImuFlags::SIDE_ROLL)
    }

    #[cfg(test)]
    pub(super) const fn roll_negative(&self) -> bool {
        self.flags.has(ImuFlags::ROLL_NEGATIVE)
    }

    /// Return orientation without the tracker's side-roll history bit.
    #[inline(always)]
    pub(super) const fn orientation(&self) -> ImuOrientation {
        ImuOrientation(self.flags.0 & ImuOrientation::MASK)
    }

    #[inline(always)]
    pub(super) fn observe(&mut self, flags: Option<ImuFlags>) {
        if let Some(decoded) = flags {
            self.fresh_left = NonZeroU8::new(IMU_STALE_MISSES);
            let mut next = TrackerFlags(decoded.bits());
            next.retain(ImuFlags::LIFTED | ImuFlags::ROLL_NEGATIVE);
            if decoded.is_side_roll() {
                next.set(TrackerFlags::PREVIOUS_SIDE_ROLL);
                if self.flags.has(TrackerFlags::PREVIOUS_SIDE_ROLL) {
                    next.set(ImuFlags::SIDE_ROLL);
                }
            }
            self.flags = next;
        } else if let Some(left) = self.fresh_left {
            self.fresh_left = NonZeroU8::new(left.get() - 1);
            if self.fresh_left.is_none() {
                self.flags = TrackerFlags::default();
            }
        }
    }
}

#[cfg(test)]
mod tests;
