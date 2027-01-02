//! Integer-only decoding and orientation tracking for VESC IMU samples.

use vesc_protocol::comm::COMM_GET_IMU_DATA;
use vesc_protocol::telemetry::IMU_ROLL_PITCH_REQUEST;
pub use vesc_protocol::telemetry::IMU_ROLL_PITCH_REQUEST_FRAME as COMM_GET_IMU_DATA_FRAME;

// The reply echoes the request header, then carries roll and pitch as `f32` radians.
const IMU_REPLY_LEN: usize = IMU_ROLL_PITCH_REQUEST.len() + 2 * core::mem::size_of::<f32>();
// Some controllers append their CAN ID.
const IMU_REPLY_WITH_ID_LEN: usize = IMU_REPLY_LEN + 1;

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
    decode_imu(payload).map(|sample| sample.flags)
}

/// A validated roll/pitch reply. Keep the original roll bits for ride effects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImuSample {
    /// Orientation flags used by the slow safety and lighting trackers.
    pub flags: ImuFlags,
    roll: u16,
}

impl ImuSample {
    /// Signed quarter-degrees, saturated at ±18° for the ride bar.
    /// The top seven fraction bits still resolve a quarter degree at full scale.
    #[must_use]
    pub fn ride_roll(self) -> i8 {
        let magnitude = self.roll & BF16_ABS_MASK;
        let units = if magnitude < 0x3b00 {
            // Less than 1/512 radian rounds to zero.
            0
        } else if magnitude >= 0x3ea0 {
            72
        } else {
            // significand * 2^(exponent - 134) radians, 917/4 quarter-degrees per radian.
            let mantissa = u32::from(magnitude & 127) | 128;
            // Keep one extra bit so the rounding increment is always 1.
            let shift = 135 - (magnitude >> 7);
            let doubled = (mantissa * 917) >> shift;
            ((doubled + 1) >> 1).to_le_bytes()[0].cast_signed()
        };
        if self.roll.cast_signed() < 0 {
            -units
        } else {
            units
        }
    }
}

/// Decode the shared IMU reply once, rejecting malformed or out-of-range samples.
#[must_use]
pub fn decode_imu(payload: &[u8]) -> Option<ImuSample> {
    // Compare bytes individually: slice equality would link `memcmp`.
    if (payload.len() != IMU_REPLY_LEN && payload.len() != IMU_REPLY_WITH_ID_LEN)
        || payload[0] != COMM_GET_IMU_DATA
        || payload[1] != IMU_ROLL_PITCH_REQUEST[1]
        || payload[2] != IMU_ROLL_PITCH_REQUEST[2]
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
    Some(ImuSample {
        flags: ImuFlags(bits),
        roll: roll_bf16,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vesc_protocol::telemetry::{
        decode_imu_roll_pitch, encode_imu_roll_pitch, radians_bits_to_degrees,
    };

    #[test]
    fn ride_roll_is_symmetric_monotone_and_bounded() {
        let roll = |angle: f32| {
            decode_imu(&encode_imu_roll_pitch(angle.to_radians().to_bits(), 0))
                .unwrap()
                .ride_roll()
        };
        let mut prev = 0;
        for quarter in 0_i16..=720 {
            let deg = f32::from(quarter) / 4.0;
            let value = roll(deg);
            assert_eq!(roll(-deg), -value);
            assert!(value >= prev && value <= 72);
            assert!((i16::from(value) - quarter.min(72)).abs() <= 1);
            prev = value;
        }
        assert_eq!(roll(2.0), 8);
        assert_eq!(roll(18.0), 72);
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
            let raw = encode_imu_roll_pitch(roll_bits, pitch_bits);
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
            !decode_imu_flags(&encode_imu_roll_pitch(0xbc0e_ffff, 0))
                .unwrap()
                .is_roll_negative()
        );
        assert!(
            decode_imu_flags(&encode_imu_roll_pitch(0xbc0f_0000, 0))
                .unwrap()
                .is_roll_negative()
        );
        assert!(decode_imu_flags(&encode_imu_roll_pitch(0x4049_ffff, 0)).is_some());
        assert_eq!(
            decode_imu_flags(&encode_imu_roll_pitch(0x404a_0000, 0)),
            None
        );
        // Reject NaN, Inf, > 180 deg, and bad header/length.
        assert_eq!(
            decode_imu_flags(&encode_imu_roll_pitch(0x7fc0_0000, 0)),
            None
        );
        assert_eq!(
            decode_imu_flags(&encode_imu_roll_pitch(0, 0x7f80_0000)),
            None
        );
        assert_eq!(
            decode_imu_flags(&encode_imu_roll_pitch(0x40c9_0fdb, 0)),
            None
        );
        assert_eq!(decode_imu_flags(&[65, 0, 3, 0, 0]), None);
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
