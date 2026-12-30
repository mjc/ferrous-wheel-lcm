//! Domain values shared by the application, menu and power tests.
use lcm_core::{FootpadState, LcmBrightness, Percent, RefloatState};
use proptest::prelude::*;

pub(crate) fn arb_footpad() -> impl Strategy<Value = FootpadState> {
    (0u8..4).prop_map(|id| FootpadState::from_wire_id(id).unwrap())
}

pub(crate) fn arb_refloat_state() -> impl Strategy<Value = RefloatState> {
    (0u8..16).prop_map(|id| RefloatState::from_nibble(id).unwrap())
}

pub(crate) fn arb_brightness() -> impl Strategy<Value = LcmBrightness> {
    let percent = || (0u8..=100).prop_map(|v| Percent::try_new(v).unwrap());
    (percent(), percent(), percent()).prop_map(|(r, i, s)| LcmBrightness::new(r, i, s))
}
