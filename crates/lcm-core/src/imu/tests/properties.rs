use super::*;
use proptest::prelude::*;

proptest! {
    #[test]
    fn decode_imu_flags_matches_decoded_roll_pitch_for_all_integer_degrees(
        roll_deg in -180i16..=180,
        pitch_deg in -180i16..=180,
        with_id in any::<bool>(),
        id in any::<u8>(),
    ) {
        let roll_bits = f32::from(roll_deg).to_radians().to_bits();
        let pitch_bits = f32::from(pitch_deg).to_radians().to_bits();
        let raw11 = encode_imu_roll_pitch(roll_bits, pitch_bits);
        let mut raw12 = [0u8; 12];
        raw12[..11].copy_from_slice(&raw11);
        raw12[11] = id;
        let payload: &[u8] = if with_id { &raw12 } else { &raw11 };

        let s = decode_imu_roll_pitch(payload).expect("valid integer degrees");
        let f = decode_imu_flags(payload).expect("valid integer degrees");

        prop_assert_eq!(f.is_lifted(), (76..105).contains(&s.pitch_degrees));
        prop_assert_eq!(f.is_side_roll(), s.roll_degrees.unsigned_abs() >= 65);
        prop_assert_eq!(f.is_roll_negative(), s.roll_degrees < 0);
        let expected_bits = (u8::from(f.is_lifted()) * ImuFlags::LIFTED)
            | (u8::from(f.is_side_roll()) * ImuFlags::SIDE_ROLL)
            | (u8::from(f.is_roll_negative()) * ImuFlags::ROLL_NEGATIVE);
        prop_assert_eq!(f.bits(), expected_bits);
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
        let mut bad_hdr = encode_imu_roll_pitch(0, 0);
        bad_hdr[0] = cmd;
        bad_hdr[1] = mask_hi;
        bad_hdr[2] = mask_lo;
        prop_assert_eq!(decode_imu_flags(&bad_hdr), None);

        let over_bits = f32::from(bad_deg).to_radians().to_bits();
        prop_assert_eq!(decode_imu_flags(&encode_imu_roll_pitch(over_bits, 0)), None);
        prop_assert_eq!(decode_imu_flags(&encode_imu_roll_pitch(0, over_bits)), None);
    }
}
