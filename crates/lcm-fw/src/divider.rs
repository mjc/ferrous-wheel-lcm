//! Zero-overhead const-generic tick divider for fixed-period 1 kHz tasks.
#![forbid(unsafe_code)]

/// 1-byte tick divider that fires once every `PERIOD` calls to [`Self::tick`].
///
/// Counts down to `0` so [`Self::fire_first`] is all-zeros (`0x00`), allowing
/// zero-initialized firmware state without per-field init code on Thumb-1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Divider<const PERIOD: u8> {
    rem: u8,
}

impl<const PERIOD: u8> Divider<PERIOD> {
    const CHECK: () = assert!(PERIOD >= 1, "Divider PERIOD must be at least 1");

    /// Create a divider that fires after `PERIOD` ticks.
    #[inline(always)]
    #[must_use]
    pub const fn new() -> Self {
        let () = Self::CHECK;
        Self { rem: PERIOD - 1 }
    }

    /// Create a divider primed so the very first [`Self::tick`] fires immediately (`0x00`).
    #[inline(always)]
    #[must_use]
    pub const fn fire_first() -> Self {
        let () = Self::CHECK;
        Self { rem: 0 }
    }

    /// Advance by one tick and return `true` when `PERIOD` ticks have elapsed.
    #[inline(always)]
    pub fn tick(&mut self) -> bool {
        let () = Self::CHECK;
        if self.rem == 0 {
            self.rem = PERIOD - 1;
            true
        } else {
            self.rem -= 1;
            false
        }
    }

    /// Advance by one tick and return `true` only when `PERIOD` ticks have elapsed
    /// **and** `ready` is `true` (otherwise holds at `0` so it fires as soon as
    /// `ready` becomes `true`, matching the UART-idle poll gate).
    #[inline(always)]
    pub fn tick_when(&mut self, ready: bool) -> bool {
        let () = Self::CHECK;
        if self.rem == 0 {
            if ready {
                self.rem = PERIOD - 1;
                true
            } else {
                false
            }
        } else {
            self.rem -= 1;
            false
        }
    }

    /// Reset the remaining count back to a full period.
    #[inline(always)]
    pub fn reset(&mut self) {
        self.rem = PERIOD - 1;
    }
}

impl<const PERIOD: u8> Default for Divider<PERIOD> {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::Divider;

    fn assert_period<const PERIOD: u8>() {
        let mut div = Divider::<PERIOD>::new();
        assert_eq!(div, Divider::<PERIOD>::default());

        let period = u16::from(PERIOD);
        for tick in 1..=(period * 3) {
            assert_eq!(div.tick(), tick % period == 0);
        }
    }

    fn assert_fire_first<const PERIOD: u8>() {
        let mut div = Divider::<PERIOD>::fire_first();
        let period = u16::from(PERIOD);
        for tick in 1..=(period * 3) {
            assert_eq!(div.tick(), (tick - 1) % period == 0);
        }
    }

    fn assert_tick_when<const PERIOD: u8>() {
        let mut div = Divider::<PERIOD>::new();
        for _ in 0..(PERIOD - 1) {
            assert!(!div.tick_when(false));
        }

        // Stay held at PERIOD - 1 across extra unready ticks without wrapping.
        for _ in 0..5 {
            assert!(!div.tick_when(false));
        }

        // Fire immediately once ready becomes true, then resume normal period.
        assert!(div.tick_when(true));
        for _ in 0..(PERIOD - 1) {
            assert!(!div.tick_when(true));
        }
        assert!(div.tick_when(true));

        let mut primed = Divider::<PERIOD>::fire_first();
        for _ in 0..3 {
            assert!(!primed.tick_when(false));
        }
        assert!(primed.tick_when(true));
    }

    #[test]
    fn divider_is_one_byte() {
        assert_eq!(core::mem::size_of::<Divider<1>>(), 1);
        assert_eq!(core::mem::size_of::<Divider<76>>(), 1);
        assert_eq!(core::mem::size_of::<Divider<255>>(), 1);
    }

    #[test]
    fn new_and_default_fire_every_period() {
        assert_period::<1>();
        assert_period::<10>();
        assert_period::<20>();
        assert_period::<25>();
        assert_period::<76>();
        assert_period::<255>();
    }

    #[test]
    fn fire_first_fires_immediately_then_every_period() {
        assert_fire_first::<1>();
        assert_fire_first::<10>();
        assert_fire_first::<20>();
        assert_fire_first::<25>();
        assert_fire_first::<76>();
        assert_fire_first::<255>();
    }

    #[test]
    fn tick_when_defers_while_unready_and_fires_when_ready() {
        assert_tick_when::<1>();
        assert_tick_when::<20>();
        assert_tick_when::<76>();
        assert_tick_when::<255>();
    }

    #[test]
    fn reset_restarts_period() {
        let mut div = Divider::<10>::new();
        for _ in 0..9 {
            assert!(!div.tick());
        }
        div.reset();
        for _ in 0..9 {
            assert!(!div.tick());
        }
        assert!(div.tick());

        let mut primed = Divider::<76>::fire_first();
        primed.reset();
        for _ in 0..75 {
            assert!(!primed.tick());
        }
        assert!(primed.tick());
    }
}
