//! Integer-only decoding and orientation tracking for VESC IMU samples.

use vesc_protocol::comm::COMM_GET_IMU_DATA;
pub use vesc_protocol::telemetry::IMU_ROLL_PITCH_REQUEST_FRAME as COMM_GET_IMU_DATA_FRAME;

// Top 16 bits (`bfloat16`) of big-endian IEEE-754 `f32` radians are strictly
// monotonic as unsigned `u16` integers with ~0.36 deg resolution at 65..105 deg
// and ~0.002 deg resolution at 0.5 deg, separating every integer degree boundary
// while avoiding 32-bit float conversion (`radians_bits_to_degrees`, 80 B) and
// `__aeabi_uread4` on Cortex-M0.
const BF16_ABS_MASK: u16 = 0x7fff;
const BF16_NEGATIVE_0_5_DEG: u16 = 0xbc0f; // >= 0xbc0f matches roll <= ~-0.5001 deg (not -0.5 deg = 0xbc0e)
const BF16_64_5_DEG: u16 = 0x3f90; // >= ~64.46 deg; separates 64 deg (0x3f8e) and 65 deg (0x3f91)
const BF16_76_DEG: u16 = 0x3fa9; // >= ~75.65 deg; separates 75 deg (0x3fa7) and 76 deg (0x3fa9)
const BF16_LIFT_SPAN: u16 = 0x40; // 0x3fa9..=0x3fe9 covers ~75.65..=104.74 deg; rejects 105 deg (0x3fea)
const BF16_180_DEG: u16 = 0x4049; // accepts |angle| <= ~180.84 deg (incl. 180 deg = 0x4049); rejects 181 deg / Inf / NaN

/// Packed orientation flags decoded directly from IEEE-754 `COMM_GET_IMU_DATA` bits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImuFlags(u8);

impl ImuFlags {
    /// Pitch is in the ALCM lift band (`76..=104` degrees).
    pub const LIFTED: u8 = 1 << 0;
    /// Roll magnitude exceeds the side-roll threshold (`>= 65` degrees).
    pub const SIDE_ROLL: u8 = 1 << 1;
    /// Roll angle is negative (matches `<= ~-0.5001` degrees in bfloat16,
    /// covering every integer degree `<= -1`).
    pub const ROLL_NEGATIVE: u8 = 1 << 2;

    /// Return the raw flag bits.
    #[inline(always)]
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Return whether pitch is inside the lift band (`76..=104` degrees).
    #[inline(always)]
    #[must_use]
    pub const fn is_lifted(self) -> bool {
        self.0 & Self::LIFTED != 0
    }

    /// Return whether roll magnitude is at least 65 degrees.
    #[inline(always)]
    #[must_use]
    pub const fn is_side_roll(self) -> bool {
        self.0 & Self::SIDE_ROLL != 0
    }

    /// Return whether roll is negative.
    #[inline(always)]
    #[must_use]
    pub const fn is_roll_negative(self) -> bool {
        self.0 & Self::ROLL_NEGATIVE != 0
    }
}

/// Decode a `COMM_GET_IMU_DATA` short-frame payload directly into [`ImuFlags`]
/// from the top 16 bits (`bfloat16`) of big-endian IEEE-754 `f32` radians.
#[must_use]
pub fn decode_imu_flags(payload: &[u8]) -> Option<ImuFlags> {
    if (payload.len() != 11 && payload.len() != 12)
        || payload[0] != COMM_GET_IMU_DATA
        || payload[1] != 0
        || payload[2] != 3
    {
        return None;
    }
    let roll_bf16 = (u16::from(payload[3]) << 8) | u16::from(payload[4]);
    let pitch_bf16 = (u16::from(payload[7]) << 8) | u16::from(payload[8]);
    let roll_abs = roll_bf16 & BF16_ABS_MASK;
    let pitch_abs = pitch_bf16 & BF16_ABS_MASK;
    if roll_abs > BF16_180_DEG || pitch_abs > BF16_180_DEG {
        return None;
    }
    let mut bits = 0u8;
    // Single unsigned range check covers sign == 0, >= 76 deg, and <= 104 deg at once.
    if pitch_bf16.wrapping_sub(BF16_76_DEG) <= BF16_LIFT_SPAN {
        bits |= ImuFlags::LIFTED;
    }
    if roll_abs >= BF16_64_5_DEG {
        bits |= ImuFlags::SIDE_ROLL;
    }
    // The earlier magnitude check caps valid values at ~180.84 deg, so this one
    // unsigned comparison covers negative roll from ~-0.5001 through ~-180.84 deg.
    if roll_bf16 >= BF16_NEGATIVE_0_5_DEG {
        bits |= ImuFlags::ROLL_NEGATIVE;
    }
    Some(ImuFlags(bits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vesc_protocol::telemetry::{decode_imu_roll_pitch, radians_bits_to_degrees};
    fn sample(r: u32, p: u32) -> [u8; 11] {
        let mut b = [0; 11];
        b[0] = 65;
        b[2] = 3;
        b[3..7].copy_from_slice(&r.to_be_bytes());
        b[7..11].copy_from_slice(&p.to_be_bytes());
        b
    }
    #[test]
    fn golden_radian_vectors() {
        for (bits, expected) in [
            (0x0000_0000, 0),
            (0x3f49_0fdb, 45),
            (0xbf49_0fdb, -45),
            (0x3fc9_0fdb, 90),
            (0xbfc9_0fdb, -90),
            (0x4049_0fdb, 180),
            (0xc049_0fdb, -180),
        ] {
            assert_eq!(radians_bits_to_degrees(bits), Some(expected));
        }
    }
    #[test]
    fn rejects_nonfinite_and_out_of_range() {
        assert_eq!(radians_bits_to_degrees(0x7fc0_0000), None);
        assert_eq!(radians_bits_to_degrees(0x7f80_0000), None);
        assert_eq!(radians_bits_to_degrees(0x40c9_0fdb), None);
    }
    #[test]
    fn decode_imu_flags_matches_degree_orientation_and_rejects_invalid() {
        for (roll_deg, pitch_deg) in [
            (0i16, 0i16),
            (-1, 75),
            (0, 76),
            (64, 90),
            (65, 104),
            (-65, 105),
            (-180, -90),
            (180, 180),
        ] {
            let roll_bits = f32::from(roll_deg).to_radians().to_bits();
            let pitch_bits = f32::from(pitch_deg).to_radians().to_bits();
            let raw = sample(roll_bits, pitch_bits);
            let s = decode_imu_roll_pitch(&raw).unwrap();
            let f = decode_imu_flags(&raw).unwrap();
            assert_eq!(
                f.is_lifted(),
                (76..105).contains(&s.pitch_degrees),
                "{roll_deg},{pitch_deg}"
            );
            assert_eq!(
                f.is_side_roll(),
                s.roll_degrees.unsigned_abs() >= 65,
                "{roll_deg},{pitch_deg}"
            );
            assert_eq!(
                f.is_roll_negative(),
                s.roll_degrees < 0,
                "{roll_deg},{pitch_deg}"
            );
        }
        // Exact bfloat16 rounding edges: 0xbc0e_ffff (~-0.5001 deg) is not flagged,
        // 0xbc0f_0000 (~-0.5001 deg) is; 0x4049_ffff (~180.84 deg) is accepted, 0x404a_0000 is rejected.
        assert!(
            !decode_imu_flags(&sample(0xbc0e_ffff, 0))
                .unwrap()
                .is_roll_negative()
        );
        assert!(
            decode_imu_flags(&sample(0xbc0f_0000, 0))
                .unwrap()
                .is_roll_negative()
        );
        assert!(decode_imu_flags(&sample(0x4049_ffff, 0)).is_some());
        assert_eq!(decode_imu_flags(&sample(0x404a_0000, 0)), None);
        // Reject NaN, Inf, > 180 deg, and bad header/length.
        assert_eq!(decode_imu_flags(&sample(0x7fc0_0000, 0)), None);
        assert_eq!(decode_imu_flags(&sample(0, 0x7f80_0000)), None);
        assert_eq!(decode_imu_flags(&sample(0x40c9_0fdb, 0)), None);
        assert_eq!(decode_imu_flags(&[65, 0, 3, 0, 0]), None);
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
