//! Integer-only decoding and orientation tracking for VESC IMU samples.

pub use vesc_protocol::telemetry::IMU_ROLL_PITCH_REQUEST_FRAME as COMM_GET_IMU_DATA_FRAME;
use vesc_protocol::telemetry::decode_imu_roll_pitch;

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

impl ImuSample {
    /// Decode a `COMM_GET_IMU_DATA` short-frame payload (command, mask, roll, pitch,
    /// plus optional trailing VESC controller ID byte).
    #[must_use]
    pub fn decode_payload(payload: &[u8]) -> Option<Self> {
        let sample = decode_imu_roll_pitch(payload)?;
        Self::try_new(sample.pitch_degrees, sample.roll_degrees)
    }
}

/// Stateful lift and side-roll detector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImuOrientation<const SIDE_THRESHOLD_DEG: u16 = 65, const SIDE_REQUIRED_TICKS: u8 = 4> {
    side_ticks: u8,
}

impl ImuOrientation {
    /// Return true for the ALCM lift pitch band (76 through 104 degrees).
    #[must_use]
    pub const fn is_lifted(sample: ImuSample) -> bool {
        sample.pitch_deg >= 76 && sample.pitch_deg < 105
    }

    /// Return true when roll is negative (used to flip ALCM gradient direction).
    #[must_use]
    pub const fn is_roll_negative(sample: ImuSample) -> bool {
        sample.roll_deg < 0
    }
}

impl<const SIDE_THRESHOLD_DEG: u16, const SIDE_REQUIRED_TICKS: u8>
    ImuOrientation<SIDE_THRESHOLD_DEG, SIDE_REQUIRED_TICKS>
{
    /// Construct a tracker with compile-time roll threshold and dwell count.
    #[must_use]
    pub const fn new() -> Self {
        const {
            assert!(SIDE_REQUIRED_TICKS >= 1);
        }
        Self { side_ticks: 0 }
    }
    /// Update roll dwell and report a sustained side orientation.
    pub fn is_rolled_on_side(&mut self, sample: ImuSample) -> bool {
        if sample.roll_deg.unsigned_abs() >= SIDE_THRESHOLD_DEG {
            self.side_ticks = self.side_ticks.saturating_add(1);
        } else {
            self.side_ticks = 0;
        }
        self.side_ticks >= SIDE_REQUIRED_TICKS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vesc_protocol::telemetry::radians_bits_to_degrees;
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
        let mut t = ImuOrientation::<60, 3>::new();
        let s = ImuSample::try_new(90, 70).unwrap();
        assert!(ImuOrientation::is_lifted(s));
        assert!(!ImuOrientation::is_lifted(
            ImuSample::try_new(75, 0).unwrap()
        ));
        assert!(ImuOrientation::is_lifted(
            ImuSample::try_new(76, 0).unwrap()
        ));
        assert!(ImuOrientation::is_lifted(
            ImuSample::try_new(104, 0).unwrap()
        ));
        assert!(!ImuOrientation::is_lifted(
            ImuSample::try_new(105, 0).unwrap()
        ));
        assert!(ImuOrientation::is_roll_negative(
            ImuSample::try_new(0, -1).unwrap()
        ));
        assert!(!ImuOrientation::is_roll_negative(
            ImuSample::try_new(0, 0).unwrap()
        ));
        assert!(!ImuOrientation::is_roll_negative(
            ImuSample::try_new(0, 1).unwrap()
        ));
        assert!(!t.is_rolled_on_side(s));
        assert!(!t.is_rolled_on_side(s));
        assert!(t.is_rolled_on_side(s));
        assert!(!t.is_rolled_on_side(ImuSample::try_new(s.pitch_deg(), 0).unwrap()));
    }
}
