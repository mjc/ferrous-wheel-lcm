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
/// Battery alert policy and board-agnostic VESC state-of-charge tracking.
pub mod battery;
mod display;
pub use display::{Display, Headlight, HeadlightDir, HeadlightDrive};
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
    decode_values_selective_battery, is_external_shutdown_payload,
};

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
}
