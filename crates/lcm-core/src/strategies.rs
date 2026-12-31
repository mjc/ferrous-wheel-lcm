//! Shared generators for the core domain types.
#![expect(
    clippy::expect_used,
    reason = "test-only proptest strategy over validated domain bounds"
)]
use crate::{FootpadState, LcmBrightness, Percent, anim::Effect, prefs::HeadlightPreset};
use proptest::prelude::*;

pub fn arb_effect() -> impl Strategy<Value = Effect> {
    (0..Effect::COUNT).prop_map(|id| Effect::from_wire_id(id).expect("valid effect"))
}

pub fn arb_footpad_state() -> impl Strategy<Value = FootpadState> {
    prop_oneof![
        Just(FootpadState::None),
        Just(FootpadState::Left),
        Just(FootpadState::Right),
        Just(FootpadState::Both),
    ]
}

pub fn arb_preset() -> impl Strategy<Value = HeadlightPreset> {
    (0u8..4).prop_map(|id| HeadlightPreset::from_wire_id(id).expect("valid preset"))
}

pub fn arb_percent() -> impl Strategy<Value = Percent> {
    (0u8..=100).prop_map(|v| Percent::try_new(v).expect("valid percent"))
}

pub fn arb_brightness() -> impl Strategy<Value = LcmBrightness> {
    (arb_percent(), arb_percent(), arb_percent()).prop_map(|(r, i, s)| LcmBrightness::new(r, i, s))
}
