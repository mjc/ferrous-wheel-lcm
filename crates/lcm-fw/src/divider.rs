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

    /// Number of ticks after this one strictly before the next deadline.
    #[cfg(all(
        target_os = "none",
        any(feature = "imu-probe", feature = "pixel-stream")
    ))]
    pub(crate) const fn spare_ticks(&self) -> u8 {
        self.rem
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
    extern crate std;

    use super::Divider;
    use proptest::prelude::*;

    #[derive(Clone, Copy, Debug)]
    enum DivOp {
        Tick,
        TickWhen(bool),
        Reset,
    }

    fn div_op_strategy() -> impl Strategy<Value = DivOp> {
        prop_oneof![
            4 => Just(DivOp::Tick),
            4 => any::<bool>().prop_map(DivOp::TickWhen),
            1 => Just(DivOp::Reset),
        ]
    }

    fn check_divider_model<const PERIOD: u8>(
        prime: bool,
        ops: &[DivOp],
    ) -> Result<(), TestCaseError> {
        let mut div = if prime {
            Divider::<PERIOD>::fire_first()
        } else {
            Divider::<PERIOD>::new()
        };
        let period = u16::from(PERIOD);
        // Independent count-up model: `elapsed == period` means ready to fire.
        let mut elapsed = if prime { period } else { 0 };

        for &op in ops {
            match op {
                DivOp::Tick => {
                    elapsed = (elapsed + 1).min(period);
                    let expected = elapsed == period;
                    if expected {
                        elapsed = 0;
                    }
                    prop_assert_eq!(div.tick(), expected);
                }
                DivOp::TickWhen(ready) => {
                    elapsed = (elapsed + 1).min(period);
                    let expected = elapsed == period && ready;
                    if expected {
                        elapsed = 0;
                    }
                    prop_assert_eq!(div.tick_when(ready), expected);
                }
                DivOp::Reset => {
                    elapsed = 0;
                    div.reset();
                }
            }
        }
        Ok(())
    }

    fn assert_period<const PERIOD: u8>() {
        let mut div = Divider::<PERIOD>::new();
        assert_eq!(div, Divider::<PERIOD>::default());

        let period = u16::from(PERIOD);
        for tick in 1..=(period * 3) {
            assert_eq!(div.tick(), tick % period == 0);
        }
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

    proptest! {
        #[test]
        fn divider_state_machine_matches_count_up_model(
            prime in any::<bool>(),
            ops in prop::collection::vec(div_op_strategy(), 0..=120),
        ) {
            check_divider_model::<1>(prime, &ops)?;
            check_divider_model::<2>(prime, &ops)?;
            check_divider_model::<10>(prime, &ops)?;
            check_divider_model::<20>(prime, &ops)?;
            check_divider_model::<25>(prime, &ops)?;
            check_divider_model::<76>(prime, &ops)?;
            check_divider_model::<255>(prime, &ops)?;
        }
    }
}
