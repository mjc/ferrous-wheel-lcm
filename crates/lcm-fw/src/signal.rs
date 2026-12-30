//! Zero-sized electrical polarity wrappers for `embedded-hal` 1.0 pins.
//!
//! Wrapping raw pins in [`ActiveLow`] or [`ActiveHigh`] keeps electrical
//! polarity at the board pin definition so application and bootloader logic
//! speak strictly in logical active/inactive terms with zero runtime overhead.

#![forbid(unsafe_code)]

use core::convert::Infallible;
use embedded_hal::digital::{InputPin, OutputPin, PinState};

/// Logical digital input whose electrical polarity is encoded in its type.
pub trait ActiveInput {
    /// Return `true` when the signal is in its active electrical state.
    fn is_active(&mut self) -> bool;
}

/// Logical digital output whose electrical polarity is encoded in its type.
pub trait ActiveOutput {
    /// Drive the signal to its active (`true`) or inactive (`false`) state.
    fn set_active(&mut self, active: bool);

    /// Drive the signal to its active electrical state.
    #[inline(always)]
    fn activate(&mut self) {
        self.set_active(true);
    }

    /// Drive the signal to its inactive electrical state.
    #[inline(always)]
    fn deactivate(&mut self) {
        self.set_active(false);
    }
}

/// Digital signal wrapper whose electrical polarity is encoded in `ACTIVE_HIGH`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signal<P, const ACTIVE_HIGH: bool>(P);

/// Active-low digital signal wrapper (logical `true` maps to electrical `Low`).
pub type ActiveLow<P> = Signal<P, false>;

/// Active-high digital signal wrapper (logical `true` maps to electrical `High`).
pub type ActiveHigh<P> = Signal<P, true>;

impl<P, const ACTIVE_HIGH: bool> Signal<P, ACTIVE_HIGH> {
    /// Wrap `pin` with the configured electrical polarity.
    #[must_use]
    pub const fn new(pin: P) -> Self {
        Self(pin)
    }

    /// Borrow the wrapped raw pin.
    #[must_use]
    pub const fn inner(&self) -> &P {
        &self.0
    }

    /// Mutably borrow the wrapped raw pin.
    #[must_use]
    pub const fn inner_mut(&mut self) -> &mut P {
        &mut self.0
    }
}

impl<P: InputPin<Error = Infallible>, const ACTIVE_HIGH: bool> ActiveInput
    for Signal<P, ACTIVE_HIGH>
{
    #[inline(always)]
    fn is_active(&mut self) -> bool {
        if ACTIVE_HIGH {
            let Ok(high) = self.0.is_high();
            high
        } else {
            let Ok(low) = self.0.is_low();
            low
        }
    }
}

impl<P: OutputPin<Error = Infallible>, const ACTIVE_HIGH: bool> ActiveOutput
    for Signal<P, ACTIVE_HIGH>
{
    #[inline(always)]
    fn set_active(&mut self, active: bool) {
        let Ok(()) = self.0.set_state(PinState::from(active == ACTIVE_HIGH));
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use embedded_hal::digital::ErrorType;
    use proptest::prelude::*;

    #[derive(Default)]
    struct MockPin {
        high: bool,
    }

    impl ErrorType for MockPin {
        type Error = Infallible;
    }

    impl InputPin for MockPin {
        fn is_high(&mut self) -> Result<bool, Self::Error> {
            Ok(self.high)
        }

        fn is_low(&mut self) -> Result<bool, Self::Error> {
            Ok(!self.high)
        }
    }

    impl OutputPin for MockPin {
        fn set_low(&mut self) -> Result<(), Self::Error> {
            self.high = false;
            Ok(())
        }

        fn set_high(&mut self) -> Result<(), Self::Error> {
            self.high = true;
            Ok(())
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum PinOp {
        SetActive(bool),
        Activate,
        Deactivate,
        Read,
    }

    fn pin_op_strategy() -> impl Strategy<Value = PinOp> {
        prop_oneof![
            any::<bool>().prop_map(PinOp::SetActive),
            Just(PinOp::Activate),
            Just(PinOp::Deactivate),
            Just(PinOp::Read),
        ]
    }

    #[test]
    fn wrappers_preserve_zero_size() {
        assert_eq!(core::mem::size_of::<ActiveLow<()>>(), 0);
        assert_eq!(core::mem::size_of::<ActiveHigh<()>>(), 0);
    }

    proptest! {
        #[test]
        fn active_low_and_active_high_are_exact_duals(
            initial_logical in any::<bool>(),
            ops in prop::collection::vec(pin_op_strategy(), 0..=40),
        ) {
            let mut low = ActiveLow::new(MockPin { high: !initial_logical });
            let mut high = ActiveHigh::new(MockPin { high: initial_logical });
            let mut logical = initial_logical;

            for op in ops {
                match op {
                    PinOp::SetActive(active) => {
                        low.set_active(active);
                        high.set_active(active);
                        logical = active;
                    }
                    PinOp::Activate => {
                        low.activate();
                        high.activate();
                        logical = true;
                    }
                    PinOp::Deactivate => {
                        low.deactivate();
                        high.deactivate();
                        logical = false;
                    }
                    PinOp::Read => {
                        prop_assert_eq!(low.is_active(), logical);
                        prop_assert_eq!(high.is_active(), logical);
                    }
                }
                prop_assert_eq!(low.inner().high, !logical);
                prop_assert_eq!(high.inner().high, logical);
                prop_assert_eq!(low.inner().high, !high.inner().high);
                prop_assert_eq!(low.is_active(), logical);
                prop_assert_eq!(high.is_active(), logical);
            }
        }
    }
}
