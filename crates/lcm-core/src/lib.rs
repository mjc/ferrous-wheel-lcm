//! Allocation-free community light module protocol and display policy.
#![no_std]
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::as_conversions,
        clippy::cast_lossless,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )
)]

/// Maximum Refloat poll response with all 64 optional bytes.
pub const MAX_FRAME: usize = refloat_protocol::MAX_LCM_POLL_FRAME;

/// Upper bounds (mV/cell) of each 10% interval starting at `STD_MIN_MV` (3000 mV)
/// or `RS50_MIN_MV` (2700 mV), from `surfdado/floatwheel` `5e64fdc21` (`CheckPowerLevel`)
/// and `atom` `4a3bb362a` (`RS50`).
const STD_MIN_MV: u16 = 3000;
const RS50_MIN_MV: u16 = 2700;
const VTC6_CURVE: [u16; 10] = [3292, 3459, 3559, 3655, 3745, 3821, 3895, 4015, 4064, 4200];
const P42A_CURVE: [u16; 10] = [3342, 3460, 3543, 3618, 3695, 3776, 3854, 3938, 4065, 4200];
const DG40_CURVE: [u16; 10] = [3237, 3381, 3498, 3600, 3717, 3799, 3867, 3944, 4047, 4200];
const S50S_CURVE: [u16; 10] = [3160, 3375, 3520, 3640, 3735, 3820, 3900, 4040, 4075, 4200];
const RS50_CURVE: [u16; 10] = [2989, 3198, 3388, 3532, 3672, 3790, 3888, 4002, 4055, 4200];

#[inline(always)]
const fn widen_u16(value: u16) -> u32 {
    let [lo, hi] = value.to_le_bytes();
    u32::from_le_bytes([lo, hi, 0, 0])
}

/// Exact `decivolts * 100 / 22` (`decivolts * 50 / 11`) across all `u16`
/// decivolts without linking `__aeabi_uidiv` or `__aeabi_lmul` on Cortex-M0.
#[inline(always)]
const fn cell_mv_22s(decivolts: u16) -> u32 {
    vesc_math::scale_ratio_floor::<50, 11, { widen_u16(u16::MAX) }>(widen_u16(decivolts))
}

#[inline(always)]
const fn cell_mv_for_series(series: u8, decivolts: u16) -> u32 {
    let dv = widen_u16(decivolts);
    match series {
        15 => (dv * 6_827) >> 10,
        18 => (dv * 5_689) >> 10,
        22 => cell_mv_22s(decivolts),
        _ => dv * 5,
    }
}

/// Compute exact display-only battery percentage directly from a static curve
/// reference so Cortex-M0 firmware never copies the 20-byte table to the stack.
#[inline(never)]
const fn percent_from_curve(series: u8, min_mv: u16, upper_mv: &[u16; 10], decivolts: u16) -> u8 {
    let mv = cell_mv_for_series(series, decivolts);
    let mut low = widen_u16(min_mv);
    let mut pct = 0u8;
    let mut i = 0usize;
    while i < upper_mv.len() {
        let high = widen_u16(upper_mv[i]);
        if mv < high {
            // Quotient is strictly in 0..=9; repeated subtraction avoids
            // linking 32-bit division while staying bit-exact.
            let mut num = mv.saturating_sub(low) * 10;
            let span = high - low;
            while num >= span {
                num -= span;
                pct += 1;
            }
            return pct;
        }
        low = high;
        pct += 10;
        i += 1;
    }
    100
}

/// Pack chemistry curve shared by exact percentage estimation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryCurve {
    series: u8,
    min_mv: u16,
    upper_mv: [u16; 10],
}

impl BatteryCurve {
    /// Compute the exact cell voltage in mV for a pack voltage in tenths of a volt.
    ///
    /// Uses fixed-point reciprocals matching `dv * 100 / series` without linking
    /// 32-bit software division on Cortex-M0 (`20S` and `22S` are exact across all
    /// `u16` decivolts; `15S` and `18S` are exact up to `100.0 V` and stay strictly
    /// above `4200 mV` beyond that).
    #[inline]
    #[must_use]
    pub const fn cell_mv(self, decivolts: u16) -> u32 {
        cell_mv_for_series(self.series, decivolts)
    }

    /// Estimate exact display-only battery percentage (`0..=100`).
    #[must_use]
    pub const fn percent(self, decivolts: u16) -> u8 {
        percent_from_curve(self.series, self.min_mv, &self.upper_mv, decivolts)
    }
}

/// A board and battery combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Board {
    /// PintV, 15S VTC6.
    PintV,
    /// XRV, 15S VTC6.
    Xrv,
    /// GTV, 18S P42A.
    Gtv,
    /// Original ADV, 20S P42A.
    AdvP42a,
    /// Original ADV, 20S DG40.
    AdvDg40,
    /// ADV2, 20S 50S.
    Adv2,
    /// Atom, 22S RS50.
    Atom,
}

/// Compile-time board profile marker.
///
/// Carrying the board as a zero-sized type parameter lets host tools and
/// simulators select a board profile without runtime branching.
pub trait BoardProfile: Copy + Default {
    /// Runtime [`Board`] identifier for this compile-time profile.
    const BOARD: Board;

    /// Whether this board has the ADV2 external BMS hardware (`PD2` charge
    /// sense, cmd-202 external shutdown window, and 1 Hz `PA1` heartbeat).
    const HAS_ADV2_BMS: bool = false;
}

/// PintV compile-time board profile (15S VTC6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PintV;

impl BoardProfile for PintV {
    const BOARD: Board = Board::PintV;
}

/// XRV compile-time board profile (15S VTC6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Xrv;

impl BoardProfile for Xrv {
    const BOARD: Board = Board::Xrv;
}

/// GTV compile-time board profile (18S P42A).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gtv;

impl BoardProfile for Gtv {
    const BOARD: Board = Board::Gtv;
}

/// Original ADV compile-time board profile (20S P42A).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdvP42a;

impl BoardProfile for AdvP42a {
    const BOARD: Board = Board::AdvP42a;
}

/// Original ADV compile-time board profile (20S DG40).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdvDg40;

impl BoardProfile for AdvDg40 {
    const BOARD: Board = Board::AdvDg40;
}

/// ADV2 compile-time board profile (20S 50S).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Adv2;

impl BoardProfile for Adv2 {
    const BOARD: Board = Board::Adv2;
    const HAS_ADV2_BMS: bool = true;
}

/// Atom compile-time board profile (22S RS50).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Atom;

impl BoardProfile for Atom {
    const BOARD: Board = Board::Atom;
}

/// Compact integer-only status-bar animations and special display patterns.
pub mod anim;
/// Voltage filtering, load-sag compensation, and custom battery curve estimation.
pub mod battery;
mod display;
pub use display::{Display, Headlight, HeadlightDir, HeadlightDrive, Lights};
/// Smooth headlight PWM fader, direction crossfade, and remote brightness tracking.
pub mod fader;
/// Fixed-point VESC `COMM_GET_IMU_DATA` decoder and lift/roll orientation tracking.
pub mod imu;
/// CRC-16-protected persistent user preferences and animation slot assignments.
pub mod prefs;
#[cfg(all(test, not(target_arch = "arm")))]
mod strategies;
mod wire;
pub use wire::{
    CentiampCurrent, Decivolts, Error, FootpadState, LCM_COMMAND_EXTERNAL_SHUTDOWN_STATUS,
    LCM_COMMAND_ID, LcmBrightness, Link, Motion, Percent, ReceiveStatus, RefloatFlags,
    RefloatState, Reply, Source, Telemetry, UNIVERSAL_LCM_POLL_FRAME, VALUES_SETUP_SELECTIVE_MASK,
    VALUES_SETUP_SELECTIVE_REQUEST_FRAME, crc, decode, decode_values_selective,
    decode_values_selective_battery, encode_charge, is_external_shutdown_payload,
};

impl Board {
    /// Return the single canonical [`BatteryCurve`] for this board profile.
    #[inline]
    #[must_use]
    pub const fn battery_curve(self) -> BatteryCurve {
        match self {
            Self::PintV | Self::Xrv => BatteryCurve {
                series: 15,
                min_mv: STD_MIN_MV,
                upper_mv: VTC6_CURVE,
            },
            Self::Gtv => BatteryCurve {
                series: 18,
                min_mv: STD_MIN_MV,
                upper_mv: P42A_CURVE,
            },
            Self::AdvP42a => BatteryCurve {
                series: 20,
                min_mv: STD_MIN_MV,
                upper_mv: P42A_CURVE,
            },
            Self::AdvDg40 => BatteryCurve {
                series: 20,
                min_mv: STD_MIN_MV,
                upper_mv: DG40_CURVE,
            },
            Self::Adv2 => BatteryCurve {
                series: 20,
                min_mv: STD_MIN_MV,
                upper_mv: S50S_CURVE,
            },
            Self::Atom => BatteryCurve {
                series: 22,
                min_mv: RS50_MIN_MV,
                upper_mv: RS50_CURVE,
            },
        }
    }

    /// Compute the exact cell voltage in mV for a pack voltage in tenths of a volt.
    ///
    /// Uses fixed-point reciprocals matching `dv * 100 / series` without linking
    /// 32-bit software division on Cortex-M0 (`20S` and `22S` are exact across all
    /// `u16` decivolts; `15S` and `18S` are exact up to `100.0 V` and stay strictly
    /// above `4200 mV` beyond that).
    #[inline]
    #[must_use]
    pub const fn cell_mv(self, decivolts: u16) -> u32 {
        let series = match self {
            Self::PintV | Self::Xrv => 15,
            Self::Gtv => 18,
            Self::AdvP42a | Self::AdvDg40 | Self::Adv2 => 20,
            Self::Atom => 22,
        };
        cell_mv_for_series(series, decivolts)
    }

    /// Display-only pack estimate from tenths of a volt. Never a charge cutoff.
    #[inline(always)]
    #[must_use]
    pub fn battery(self, decivolts: u16) -> u8 {
        let (series, min_mv, curve) = match self {
            Self::PintV | Self::Xrv => (15, STD_MIN_MV, &VTC6_CURVE),
            Self::Gtv => (18, STD_MIN_MV, &P42A_CURVE),
            Self::AdvP42a => (20, STD_MIN_MV, &P42A_CURVE),
            Self::AdvDg40 => (20, STD_MIN_MV, &DG40_CURVE),
            Self::Adv2 => (20, STD_MIN_MV, &S50S_CURVE),
            Self::Atom => (22, RS50_MIN_MV, &RS50_CURVE),
        };
        percent_from_curve(series, min_mv, curve, decivolts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_profile_zsts_are_zero_sized_and_map_to_board_variants() {
        assert_eq!(core::mem::size_of::<PintV>(), 0);
        assert_eq!(core::mem::size_of::<Xrv>(), 0);
        assert_eq!(core::mem::size_of::<Gtv>(), 0);
        assert_eq!(core::mem::size_of::<AdvP42a>(), 0);
        assert_eq!(core::mem::size_of::<AdvDg40>(), 0);
        assert_eq!(core::mem::size_of::<Adv2>(), 0);
        assert_eq!(core::mem::size_of::<Atom>(), 0);

        assert_eq!(PintV::BOARD, Board::PintV);
        assert_eq!(Xrv::BOARD, Board::Xrv);
        assert_eq!(Gtv::BOARD, Board::Gtv);
        assert_eq!(AdvP42a::BOARD, Board::AdvP42a);
        assert_eq!(AdvDg40::BOARD, Board::AdvDg40);
        assert_eq!(Adv2::BOARD, Board::Adv2);
        assert_eq!(Atom::BOARD, Board::Atom);

        const {
            assert!(!PintV::HAS_ADV2_BMS);
            assert!(!Xrv::HAS_ADV2_BMS);
            assert!(!Gtv::HAS_ADV2_BMS);
            assert!(!AdvP42a::HAS_ADV2_BMS);
            assert!(!AdvDg40::HAS_ADV2_BMS);
            assert!(Adv2::HAS_ADV2_BMS);
            assert!(!Atom::HAS_ADV2_BMS);
        }
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
