//! Integer-only decoding and orientation tracking for VESC IMU samples.

use core::num::NonZeroU8;

use vesc_protocol::BeReader;

const COMM_GET_IMU_DATA: u8 = 65;
const IMU_ROLL_PITCH_MASK: u16 = 0x0003;

/// Pre-sealed short VESC packet for `COMM_GET_IMU_DATA` (65), roll and pitch mask `0x0003`.
pub const COMM_GET_IMU_DATA_FRAME: [u8; 8] = {
    let mut frame = [0; 8];
    frame[0] = vesc_protocol::SHORT_FRAME_START;
    frame[1] = 3;
    frame[2] = 65;
    frame[3] = 0;
    frame[4] = 3;
    frame[7] = vesc_protocol::SHORT_FRAME_END;
    let _ = vesc_protocol::seal_short_frame(&mut frame);
    frame
};

/// Rounded integer-degree orientation sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImuSample {
    /// Pitch in degrees, bounded to -180 through 180.
    pitch_deg: i16,
    /// Roll in degrees, bounded to -180 through 180.
    roll_deg: i16,
}
impl ImuSample {
    /// Construct an orientation sample when both angles are in range.
    #[must_use]
    pub const fn try_new(pitch_deg: i16, roll_deg: i16) -> Option<Self> {
        if pitch_deg < -180 || pitch_deg > 180 || roll_deg < -180 || roll_deg > 180 {
            None
        } else {
            Some(Self {
                pitch_deg,
                roll_deg,
            })
        }
    }
    /// Return pitch in degrees.
    #[must_use]
    pub const fn pitch_deg(self) -> i16 {
        self.pitch_deg
    }
    /// Return roll in degrees.
    #[must_use]
    pub const fn roll_deg(self) -> i16 {
        self.roll_deg
    }
}

/// Convert IEEE-754 big-endian radians to integer degrees without float operations.
fn radians_bits_to_degrees(bits: u32) -> Option<i16> {
    let sign = bits >> 31;
    let exponent = (bits >> 23) & 0xff;
    let fraction = bits & 0x7f_ffff;
    if exponent == 0xff {
        return None;
    }
    if exponent == 0 && fraction == 0 {
        return Some(0);
    }
    // Q8.8 approximation of 180/pi. Keeping 16 mantissa bits makes the
    // maximum product smaller than 2^31 for this protocol's +/- pi range.
    let coeff: u32 = 14_668;
    let mantissa = if exponent == 0 {
        fraction
    } else {
        fraction | 0x80_0000
    };
    let unbiased = if exponent == 0 {
        1i32
    } else {
        i32::try_from(exponent).ok()?
    } - 127;
    // f32 = mantissa * 2^(unbiased-23); coefficient is Q8.8.
    let mantissa_16 = mantissa >> 8;
    let product = mantissa_16 * coeff;
    let shift = 23 - unbiased;
    if shift <= 0 {
        return None;
    }
    let magnitude = if shift >= 32 {
        0
    } else {
        (product + (1u32 << (shift - 1))) >> shift
    };
    if magnitude > 180 {
        return None;
    }
    let signed = i32::try_from(magnitude).ok()?;
    i16::try_from(if sign != 0 { -signed } else { signed }).ok()
}

impl ImuSample {
    /// Decode a `COMM_GET_IMU_DATA` short-frame payload (command, mask, roll, pitch,
    /// plus optional trailing VESC controller ID byte).
    #[must_use]
    pub fn decode_payload(payload: &[u8]) -> Option<Self> {
        let mut reader = BeReader::new(payload);
        if reader.read_u8().ok()? != COMM_GET_IMU_DATA
            || reader.read_u16().ok()? != IMU_ROLL_PITCH_MASK
        {
            return None;
        }
        let roll = reader.read_u32().ok()?;
        let pitch = reader.read_u32().ok()?;
        // Upstream VESC may append a single trailing controller ID byte.
        if reader.remaining() > 1 {
            return None;
        }
        Self::try_new(
            radians_bits_to_degrees(pitch)?,
            radians_bits_to_degrees(roll)?,
        )
    }
}

/// Stateful lift and side-roll detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImuOrientation {
    side_ticks: u8,
    side_threshold_deg: u8,
    side_required_ticks: NonZeroU8,
}
impl Default for ImuOrientation {
    fn default() -> Self {
        Self {
            side_ticks: 0,
            side_threshold_deg: 65,
            side_required_ticks: NonZeroU8::new(4).unwrap(),
        }
    }
}
impl ImuOrientation {
    /// Construct a tracker with roll threshold and required consecutive samples.
    #[must_use]
    pub const fn new(side_threshold_deg: u8, side_required_ticks: NonZeroU8) -> Self {
        Self {
            side_ticks: 0,
            side_threshold_deg,
            side_required_ticks,
        }
    }
    /// Return true for the ALCM lift pitch band (76 through 105 degrees).
    #[must_use]
    pub const fn is_lifted(sample: ImuSample) -> bool {
        sample.pitch_deg >= 76 && sample.pitch_deg <= 105
    }
    /// Update roll dwell and report a sustained side orientation.
    pub fn is_rolled_on_side(&mut self, sample: ImuSample) -> bool {
        if sample.roll_deg.unsigned_abs() >= u16::from(self.side_threshold_deg) {
            self.side_ticks = self.side_ticks.saturating_add(1);
        } else {
            self.side_ticks = 0;
        }
        self.side_ticks >= self.side_required_ticks.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn payload_order_and_validation() {
        let s = ImuSample::decode_payload(&sample(0x3fc9_0fdb, 0xbf49_0fdb)).unwrap();
        assert_eq!((s.roll_deg, s.pitch_deg), (90, -45));
        let mut with_id = [0u8; 12];
        with_id[..11].copy_from_slice(&sample(0x3fc9_0fdb, 0xbf49_0fdb));
        with_id[11] = 42;
        let s12 = ImuSample::decode_payload(&with_id).unwrap();
        assert_eq!(s12, s);
    }
    #[test]
    fn lift_and_sustained_roll() {
        let mut t = ImuOrientation::new(60, NonZeroU8::new(3).unwrap());
        let s = ImuSample::try_new(90, 70).unwrap();
        assert!(ImuOrientation::is_lifted(s));
        assert!(!t.is_rolled_on_side(s));
        assert!(!t.is_rolled_on_side(s));
        assert!(t.is_rolled_on_side(s));
        assert!(!t.is_rolled_on_side(ImuSample::try_new(s.pitch_deg(), 0).unwrap()));
    }
}
