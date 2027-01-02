extern crate std;

use super::super::lighting::LightingFlags;
use super::{IMU_PREV_SIDE_ROLL, IMU_STALE_MISSES, ImuOrientation, ImuTracker};
use lcm_core::imu::{ImuFlags, decode_imu_flags};
use proptest::prelude::*;
use vesc_protocol::telemetry::encode_imu_roll_pitch;

const ZERO_RAD: u32 = 0x0000_0000;
const NINETY_DEG_RAD: u32 = 0x3fc9_0fdb;
const NEG_NINETY_DEG_RAD: u32 = 0xbfc9_0fdb;

#[test]
fn lighting_orientation_excludes_tracker_history_and_high_bits() {
    let mut imu = ImuTracker::new();
    let side_roll = encode_imu_roll_pitch(NINETY_DEG_RAD, ZERO_RAD);
    imu.observe(decode_imu_flags(&side_roll));

    // A first side-roll sample records history before confirming the orientation.
    assert!(imu.flags & IMU_PREV_SIDE_ROLL != 0);
    assert_eq!(imu.orientation().bits(), 0);
    assert_eq!(
        LightingFlags::from_orientation(imu.orientation()),
        LightingFlags::default()
    );

    let lifted_with_negative_roll = encode_imu_roll_pitch(NEG_NINETY_DEG_RAD, NINETY_DEG_RAD);
    imu.observe(decode_imu_flags(&lifted_with_negative_roll));
    let confirmed = LightingFlags::from_orientation(imu.orientation());
    assert!(confirmed.is_lifted());
    assert!(confirmed.is_side_roll());
    assert!(confirmed.is_roll_negative());
    assert!(!confirmed.parked_display());
    assert_eq!(
        LightingFlags::from_orientation(ImuOrientation(u8::MAX)),
        confirmed
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn imu_tracker_cadence_retention_rejection_and_expiry(
        ops in prop::collection::vec(
            prop_oneof![
                3 => (
                    prop_oneof![Just(ZERO_RAD), Just(NINETY_DEG_RAD), Just(NEG_NINETY_DEG_RAD), any::<u32>()],
                    prop_oneof![Just(ZERO_RAD), Just(NINETY_DEG_RAD), Just(NEG_NINETY_DEG_RAD), any::<u32>()],
                ).prop_map(|(r, p)| Some(std::vec::Vec::from(encode_imu_roll_pitch(r, p)))),
                2 => Just(None),
                1 => prop::collection::vec(any::<u8>(), 0..=6usize).prop_map(Some),
            ],
            1..=80,
        ),
    ) {
        let mut imu = ImuTracker::new();
        let mut model_flags = 0u8;
        let mut model_fresh = 0u8;

        for op in ops {
            let slice = op.as_deref();
            imu.observe(slice.and_then(lcm_core::imu::decode_imu).map(|sample| sample.flags));
            if let Some(decoded) = slice.and_then(decode_imu_flags) {
                model_fresh = IMU_STALE_MISSES;
                let mut next = decoded.bits() & (ImuFlags::LIFTED | ImuFlags::ROLL_NEGATIVE);
                if decoded.is_side_roll() {
                    next |= IMU_PREV_SIDE_ROLL;
                    if model_flags & IMU_PREV_SIDE_ROLL != 0 {
                        next |= ImuFlags::SIDE_ROLL;
                    }
                }
                model_flags = next;
            } else if let Some(next) = model_fresh.checked_sub(1) {
                model_fresh = next;
                if next == 0 {
                    model_flags = 0;
                }
            }
            prop_assert_eq!(imu.lifted(), model_flags & ImuFlags::LIFTED != 0);
            prop_assert_eq!(imu.rolled_on_side(), model_flags & ImuFlags::SIDE_ROLL != 0);
            prop_assert_eq!(imu.roll_negative(), model_flags & ImuFlags::ROLL_NEGATIVE != 0);
            prop_assert_eq!(
                imu.orientation().bits(),
                model_flags & (ImuFlags::LIFTED | ImuFlags::SIDE_ROLL | ImuFlags::ROLL_NEGATIVE)
            );
            if model_fresh == 0 {
                prop_assert_eq!(imu.orientation().bits(), 0);
            }
        }
    }

}
