use super::*;
use proptest::prelude::*;

proptest! {
    #[test]
    fn imu_sample_try_new_validates_degree_bounds(pitch in any::<i16>(), roll in any::<i16>()) {
        let valid = (-180..=180).contains(&pitch) && (-180..=180).contains(&roll);
        match ImuSample::try_new(pitch, roll) {
            Some(s) => {
                prop_assert!(valid);
                prop_assert_eq!(s.pitch_deg(), pitch);
                prop_assert_eq!(s.roll_deg(), roll);
            }
            None => prop_assert!(!valid),
        }
    }

    #[test]
    fn decode_imu_flags_matches_sample_orientation_for_all_integer_degrees(
        roll_deg in -180i16..=180,
        pitch_deg in -180i16..=180,
        with_id in any::<bool>(),
        id in any::<u8>(),
    ) {
        let roll_bits = f32::from(roll_deg).to_radians().to_bits();
        let pitch_bits = f32::from(pitch_deg).to_radians().to_bits();
        let raw11 = sample(roll_bits, pitch_bits);
        let mut raw12 = [0u8; 12];
        raw12[..11].copy_from_slice(&raw11);
        raw12[11] = id;
        let payload: &[u8] = if with_id { &raw12 } else { &raw11 };

        let s = ImuSample::decode_payload(payload).expect("valid integer degrees");
        let f = decode_imu_flags(payload).expect("valid integer degrees");
        let mut orient = ImuOrientation::<65, 1>::new();

        prop_assert_eq!(f.is_lifted(), ImuOrientation::is_lifted(s));
        prop_assert_eq!(f.is_side_roll(), orient.is_rolled_on_side(s));
        prop_assert_eq!(f.is_roll_negative(), ImuOrientation::is_roll_negative(s));
        let expected_bits = (u8::from(f.is_lifted()) * ImuFlags::LIFTED)
            | (u8::from(f.is_side_roll()) * ImuFlags::SIDE_ROLL)
            | (u8::from(f.is_roll_negative()) * ImuFlags::ROLL_NEGATIVE);
        prop_assert_eq!(f.bits(), expected_bits);
    }

    #[test]
    fn orientation_dwell_matches_trailing_run_model(
        rolls in prop::collection::vec(-180i16..=180, 0..40),
    ) {
        let mut orient = ImuOrientation::<65, 4>::new();
        let mut run = 0usize;
        for roll in rolls {
            let s = ImuSample::try_new(0, roll).expect("valid roll");
            if roll.unsigned_abs() >= 65 {
                run += 1;
            } else {
                run = 0;
            }
            prop_assert_eq!(orient.is_rolled_on_side(s), run >= 4);
        }
    }

    #[test]
    fn decode_imu_flags_arbitrary_bytes_never_panic(
        data in prop::collection::vec(any::<u8>(), 0..20),
    ) {
        if let Some(_flags) = decode_imu_flags(&data) {
            prop_assert!(data.len() == 11 || data.len() == 12);
            prop_assert_eq!(&data[..3], &[COMM_GET_IMU_DATA, 0, 3]);
        }
    }

    #[test]
    fn decode_imu_flags_rejects_bad_headers_and_over_pi_rad(
        cmd in any::<u8>(),
        mask_hi in any::<u8>(),
        mask_lo in any::<u8>(),
        bad_deg in prop_oneof![182i16..=360, -360i16..=-182],
    ) {
        prop_assume!(cmd != COMM_GET_IMU_DATA || mask_hi != 0 || mask_lo != 3);
        let mut bad_hdr = sample(0, 0);
        bad_hdr[0] = cmd;
        bad_hdr[1] = mask_hi;
        bad_hdr[2] = mask_lo;
        prop_assert_eq!(decode_imu_flags(&bad_hdr), None);

        let over_bits = f32::from(bad_deg).to_radians().to_bits();
        prop_assert_eq!(decode_imu_flags(&sample(over_bits, 0)), None);
        prop_assert_eq!(decode_imu_flags(&sample(0, over_bits)), None);
    }
}
