//! Short VESC / Refloat link state machine and telemetry decoder.
//!
//! Refloat wire protocol definitions (`RefloatState`, `LcmFlags`, `LcmMotion`,
//! `COMMAND_LCM_POLL`, `COMMAND_CHARGING_STATE`) live in [`refloat_protocol`].

use crate::{Board, MAX_FRAME};
use core::num::NonZeroU8;
pub use lcm_protocol::crc;
pub use refloat_protocol::{
    Decivolts, FootpadState, LcmBrightness, LcmFlags as RefloatFlags, LcmMotion as Motion, Percent,
    RefloatState, encode_charging_state_frame as encode_charge,
};
use refloat_protocol::{LcmPollReply, decode_lcm_poll_payload, encode_lcm_poll_frame};
use vesc_protocol::comm::{COMM_CUSTOM_APP_DATA, COMM_GET_VALUES, COMM_GET_VALUES_SETUP_SELECTIVE};
use vesc_protocol::telemetry::decode_values_view as decode_vesc_values_view;
pub use vesc_units::CentiampCurrent;

/// Unified Refloat identification poll frame used by universal LCM firmware.
pub const UNIVERSAL_LCM_POLL_FRAME: [u8; 20] = encode_lcm_poll_frame::<20>(b"FWLCM_0_1_0\0");

/// ALCM compact `COMM_GET_VALUES_SETUP_SELECTIVE` bitmask (20-byte reply):
/// `curr_in` (3), `duty_now` (4), `rpm` (5), `v_in` (7), `battery_level` (8),
/// and `fault_code` (16).
pub const VALUES_SETUP_SELECTIVE_MASK: u32 = 0x0001_01b8;

/// Pre-sealed short UART frame requesting `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`)
/// with [`VALUES_SETUP_SELECTIVE_MASK`].
pub const VALUES_SETUP_SELECTIVE_REQUEST_FRAME: [u8; 10] = {
    let [m0, m1, m2, m3] = VALUES_SETUP_SELECTIVE_MASK.to_be_bytes();
    let mut frame = [
        0,
        0,
        COMM_GET_VALUES_SETUP_SELECTIVE,
        m0,
        m1,
        m2,
        m3,
        0,
        0,
        0,
    ];
    let _ = vesc_protocol::seal_short_frame(&mut frame);
    frame
};

/// Surfdado LCM custom app-data command ID (`COMM_CUSTOM_APP_DATA = 36`).
pub const LCM_COMMAND_ID: u8 = 202;
/// Surfdado subcommand signaling an external shutdown status change.
pub const LCM_COMMAND_EXTERNAL_SHUTDOWN_STATUS: u8 = 0;

/// Return `true` when a decoded short-frame payload is Surfdado's ADV2
/// external shutdown command (`[COMM_CUSTOM_APP_DATA, 202, 0, 1]`).
#[inline(always)]
#[must_use]
pub const fn is_external_shutdown_payload(payload: &[u8]) -> bool {
    payload.len() == 4
        && payload[0] == COMM_CUSTOM_APP_DATA
        && payload[1] == LCM_COMMAND_ID
        && payload[2] == LCM_COMMAND_EXTERNAL_SHUTDOWN_STATUS
        && payload[3] == 1
}

/// Sentinel stored in [`Link::last_vesc_battery_pct`] when no VESC
/// `battery_level` percentage is active (`Percent` is bounded to `0..=100`).
const NO_VESC_BATTERY_PCT: u8 = u8::MAX;

/// Maximum absolute electrical RPM allowed for guarded shutdown.
const SHUTDOWN_MAX_ERPM: u32 = 10;
/// Maximum absolute battery current (centiamps) allowed for guarded shutdown.
const SHUTDOWN_MAX_CENTIAMPS: u32 = 100;
/// Consecutive missed Refloat polls allowed before falling back to VESC setup-selective values.
const REFLOAT_MAX_MISSES: u8 = 2;
/// Number of VESC fallback slots spent before reprobing Refloat.
const VESC_FALLBACK_SLOTS: u8 = 49;

#[inline(always)]
const fn is_safe_parked_flags(
    state: RefloatState,
    motion: Motion,
    pads_clear: bool,
    handtest: bool,
) -> bool {
    match motion {
        Motion::Parked { .. } => state.allows_shutdown() && pads_clear && !handtest,
        Motion::Riding { .. } => false,
    }
}

/// Rejected packet. Invalid input never counts as a successful poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Missing delimiter, bad CRC, or incorrect frame length.
    Frame,
    /// Unsupported command or invalid telemetry fields.
    Payload,
    /// No matching request in flight.
    Unexpected,
}

#[cfg(not(target_os = "none"))]
impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Frame => f.write_str("invalid short frame"),
            Self::Payload => f.write_str("invalid telemetry payload"),
            Self::Unexpected => f.write_str("unexpected telemetry reply"),
        }
    }
}

#[cfg(not(target_os = "none"))]
impl core::error::Error for Error {}

/// Protocol-specific payload carried by a [`Telemetry`] sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// External Refloat light-module poll.
    Refloat {
        /// Low four bits of Refloat state.
        state: RefloatState,
        /// Refloat handtest flag.
        handtest: bool,
        /// Validated riding, idle, and status-bar brightness percentages (`0..=100`).
        brightness: Option<LcmBrightness>,
    },
    /// Generic VESC `GET_VALUES` fallback.
    Vesc,
}

#[inline(always)]
fn telemetry_from_refloat(sample: &refloat_protocol::LcmSample<'_>) -> Telemetry {
    let flags = sample.flags();
    Telemetry {
        source: Source::Refloat {
            state: flags.state,
            handtest: flags.handtest,
            brightness: sample.brightness(),
        },
        motion: sample.motion(),
        pads: flags.footpad,
        fault: NonZeroU8::new(sample.fault()),
        erpm: i32::from(sample.erpm()),
        input_current: CentiampCurrent::from_centiamps(i32::from(sample.input_amps()) * 100),
        decivolts: sample.voltage(),
    }
}

/// One complete sample. No pointers into the receive buffer survive decoding.
///
/// 4-byte fields come first with `#[repr(C, align(4))]` so Cortex-M0 accesses
/// `erpm` and `input_current` with native `ldr`/`str` instead of `__aeabi_uread4`/`uwrite4`.
#[repr(C, align(4))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Telemetry {
    /// Electrical RPM.
    pub erpm: i32,
    /// Signed battery current in hundredths of an amp.
    pub input_current: CentiampCurrent,
    /// Wire format and protocol-specific fields (4-byte aligned at offset 8).
    pub source: Source,
    /// Validated positive pack voltage in tenths of a volt (`1..=32767`).
    pub decivolts: Decivolts,
    /// State used for display only.
    pub motion: Motion,
    /// Left and right footpad contact state.
    pub pads: FootpadState,
    /// Non-zero motor fault code, or `None` when healthy.
    pub fault: Option<NonZeroU8>,
}

impl Telemetry {
    /// Return the validated Refloat brightness percentages, if present.
    #[inline(always)]
    #[must_use]
    pub const fn brightness(&self) -> Option<LcmBrightness> {
        match self.source {
            Source::Refloat { brightness, .. } => brightness,
            Source::Vesc => None,
        }
    }

    #[inline(always)]
    const fn is_stationary_refloat(&self) -> bool {
        let Source::Refloat {
            state, handtest, ..
        } = self.source
        else {
            return false;
        };
        is_safe_parked_flags(state, self.motion, true, handtest)
            && self.erpm.unsigned_abs() <= SHUTDOWN_MAX_ERPM
            && self.input_current.as_centiamps().unsigned_abs() <= SHUTDOWN_MAX_CENTIAMPS
    }

    /// Return `true` when this sample is a fresh, idle Refloat reading that
    /// qualifies for guarded button-hold shutdown.
    #[inline(always)]
    #[must_use]
    pub const fn is_safe_parked_for_shutdown(&self) -> bool {
        self.is_stationary_refloat() && self.pads.is_clear()
    }

    /// Return `true` when this sample is a fresh, stationary Refloat reading
    /// suitable for footpad-driven settings menu navigation (allows footpad contact).
    #[inline(always)]
    #[must_use]
    pub const fn is_stationary_for_menu(&self) -> bool {
        self.is_stationary_refloat()
    }

    /// Return `true` when this sample is an active Refloat reading in
    /// [`RefloatState::RunningFlywheel`] mode.
    #[inline(always)]
    #[must_use]
    pub const fn is_flywheel(&self) -> bool {
        match self.source {
            Source::Refloat {
                state: RefloatState::RunningFlywheel,
                ..
            } => true,
            Source::Refloat { .. } | Source::Vesc => false,
        }
    }

    /// Return `true` when this sample is a fresh, stationary generic VESC
    /// `GET_VALUES` fallback reading (no Refloat/FOB telemetry present).
    ///
    /// Reuses [`Motion::Parked`] (`|erpm| <= 100`, `|input_centiamps| <= 100`)
    /// from the `GET_VALUES` decoder so Thumb-1 avoids duplicate range checks.
    /// Generic VESC telemetry lacks footpad and balance state, so callers may
    /// use it only for a deliberate manual button-hold shutdown, never for
    /// automatic idle shutdown, menu access, or remote commands.
    #[inline(always)]
    #[must_use]
    pub const fn is_stationary_vesc_for_shutdown(&self) -> bool {
        match (self.source, self.motion) {
            (Source::Vesc, Motion::Parked { .. }) => true,
            (Source::Vesc, Motion::Riding { .. }) | (Source::Refloat { .. }, _) => false,
        }
    }
}

/// A disabled external module is an explicit response with no telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// Refloat returned the header alone.
    Disabled,
    /// Validated telemetry.
    Sample(Telemetry),
}

#[inline(always)]
fn frame_body(frame: &[u8]) -> Result<&[u8], Error> {
    if frame.len() > MAX_FRAME {
        return Err(Error::Frame);
    }
    vesc_protocol::parse_short_frame(frame).ok_or(Error::Frame)
}

#[inline(always)]
const fn permille_to_percent(permille: u16) -> u8 {
    let [lo, hi] = permille.to_le_bytes();
    vesc_math::scale_ratio_floor::<1, 10, 1_000>(u32::from_le_bytes([lo, hi, 0, 0])).to_le_bytes()
        [0]
}

#[inline(always)]
fn vesc_telemetry(
    duty: u8,
    erpm: i32,
    input_current: CentiampCurrent,
    decivolts: Decivolts,
    fault: Option<NonZeroU8>,
) -> Telemetry {
    let motion = if erpm.unsigned_abs() > 100 || input_current.as_centiamps().unsigned_abs() > 100 {
        Motion::Riding {
            duty,
            inverted: false,
        }
    } else {
        Motion::Parked { pitch: 0 }
    };
    Telemetry {
        source: Source::Vesc,
        motion,
        pads: FootpadState::None,
        fault,
        erpm,
        input_current,
        decivolts,
    }
}

fn decode_values(body: &[u8]) -> Result<Telemetry, Error> {
    let values = decode_vesc_values_view(body).ok_or(Error::Payload)?;
    let voltage = Decivolts::from_wire_i16(values.decivolts()).ok_or(Error::Payload)?;
    Ok(vesc_telemetry(
        values.duty_percent(),
        values.erpm(),
        values.input_current(),
        voltage,
        NonZeroU8::new(values.fault()),
    ))
}

/// Decode a `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`) payload matching
/// [`VALUES_SETUP_SELECTIVE_MASK`], returning `(telemetry, battery_level)`.
///
/// Out-of-range `battery_level` values (outside `0..=1000` permille) yield
/// `None` without rejecting the rest of the telemetry sample.
///
/// # Errors
///
/// Returns [`Error::Payload`] when the command, echoed mask, length, duty,
/// or pack voltage is invalid.
#[inline(never)]
pub fn decode_values_selective(body: &[u8]) -> Result<(Telemetry, Option<Percent>), Error> {
    let Some(prefix) = body.first_chunk::<20>() else {
        return Err(Error::Payload);
    };
    let [m0, m1, m2, m3] = VALUES_SETUP_SELECTIVE_MASK.to_be_bytes();
    if prefix[0] != COMM_GET_VALUES_SETUP_SELECTIVE
        || prefix[1] != m0
        || prefix[2] != m1
        || prefix[3] != m2
        || prefix[4] != m3
    {
        return Err(Error::Payload);
    }
    let duty_abs = i16::from_be_bytes([prefix[9], prefix[10]]).unsigned_abs();
    if duty_abs > 1000 {
        return Err(Error::Payload);
    }
    let voltage = Decivolts::from_wire_i16(i16::from_be_bytes([prefix[15], prefix[16]]))
        .ok_or(Error::Payload)?;
    let battery_raw = u16::from_be_bytes([prefix[17], prefix[18]]);
    let battery_pct = if battery_raw <= 1000 {
        Percent::try_new(permille_to_percent(battery_raw))
    } else {
        None
    };
    let input_current = CentiampCurrent::from_centiamps(i32::from_be_bytes([
        prefix[5], prefix[6], prefix[7], prefix[8],
    ]));
    let erpm = i32::from_be_bytes([prefix[11], prefix[12], prefix[13], prefix[14]]);
    let duty = permille_to_percent(duty_abs);
    Ok((
        vesc_telemetry(
            duty,
            erpm,
            input_current,
            voltage,
            NonZeroU8::new(prefix[19]),
        ),
        battery_pct,
    ))
}

/// Decode exactly one UART frame. The receive driver must discard partial
/// frames on timeout or overrun. Optional relay bytes never dispatch commands.
pub fn decode(frame: &[u8]) -> Result<Reply, Error> {
    let body = frame_body(frame)?;
    match body.first() {
        Some(&COMM_GET_VALUES) => decode_values(body).map(Reply::Sample),
        Some(&COMM_GET_VALUES_SETUP_SELECTIVE) => {
            decode_values_selective(body).map(|(sample, _)| Reply::Sample(sample))
        }
        _ => match decode_lcm_poll_payload(body).map_err(|_| Error::Payload)? {
            LcmPollReply::Disabled => Ok(Reply::Disabled),
            LcmPollReply::Active(sample) => Ok(Reply::Sample(telemetry_from_refloat(&sample))),
        },
    }
}

/// Protocol discovery and fallback state for [`Link`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkPhase {
    /// Polling Refloat (`identified == false` sends the board identity string);
    /// counts consecutive missed probes (`0..=2`).
    Refloat { identified: bool, misses: u8 },
    /// Spending `remaining` slots (`1..=49`) on generic VESC `GET_VALUES` before reprobing.
    VescFallback { remaining: u8 },
}

impl Default for LinkPhase {
    fn default() -> Self {
        Self::Refloat {
            identified: false,
            misses: 0,
        }
    }
}

impl LinkPhase {
    const fn on_miss(self) -> Self {
        match self {
            Self::Refloat { identified, misses } if misses < REFLOAT_MAX_MISSES => Self::Refloat {
                identified,
                misses: misses + 1,
            },
            Self::Refloat { .. } | Self::VescFallback { .. } => Self::VescFallback {
                remaining: VESC_FALLBACK_SLOTS,
            },
        }
    }
}

/// Wire protocol of the single outstanding request in [`Link`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingSource {
    Refloat,
    Vesc,
}

/// Single outstanding request. Start a new slot only after a reply or timeout.
pub struct Link {
    pending: Option<PendingSource>,
    phase: LinkPhase,
    last_vesc_battery_pct: u8,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            pending: None,
            phase: LinkPhase::default(),
            last_vesc_battery_pct: NO_VESC_BATTERY_PCT,
        }
    }
}

impl Link {
    /// Return the VESC-reported `battery_level` percentage from the most recent
    /// accepted `COMM_GET_VALUES_SETUP_SELECTIVE` reply, or `None` when the
    /// latest sample came from Refloat, `COMM_GET_VALUES`, or lacked a valid
    /// percentage.
    #[inline(always)]
    #[must_use]
    pub const fn last_vesc_battery_pct(&self) -> Option<Percent> {
        Percent::try_new(self.last_vesc_battery_pct)
    }

    /// Return `true` while the link is in generic VESC fallback mode (already
    /// polling `COMM_GET_VALUES_SETUP_SELECTIVE` on every telemetry slot).
    #[inline(always)]
    #[must_use]
    pub const fn in_vesc_fallback(&self) -> bool {
        match self.phase {
            LinkPhase::VescFallback { .. } => true,
            LinkPhase::Refloat { .. } => false,
        }
    }

    /// Return the next short packet for universal board-agnostic firmware.
    pub fn request_universal(&mut self) -> &'static [u8] {
        self.request_with(&UNIVERSAL_LCM_POLL_FRAME)
    }

    /// Return the next short packet. After three missed polls or a disabled
    /// response, spend 49 slots on `COMM_GET_VALUES_SETUP_SELECTIVE` before
    /// rechecking Refloat.
    pub fn request(&mut self, board: Board) -> &'static [u8] {
        let identify: &'static [u8] = match board {
            Board::PintV => &const { encode_lcm_poll_frame::<20>(b"PintV_0_1_0\0") },
            Board::Xrv => &const { encode_lcm_poll_frame::<18>(b"XRV_0_1_0\0") },
            Board::Gtv => &const { encode_lcm_poll_frame::<18>(b"GTV_0_1_0\0") },
            Board::AdvP42a | Board::AdvDg40 => {
                &const { encode_lcm_poll_frame::<18>(b"ADV_0_1_0\0") }
            }
            Board::Adv2 => &const { encode_lcm_poll_frame::<19>(b"ADV2_0_1_0\0") },
            Board::Atom => &const { encode_lcm_poll_frame::<19>(b"Atom_0_1_0\0") },
        };
        self.request_with(identify)
    }

    #[inline(always)]
    fn request_with(&mut self, identify_frame: &'static [u8]) -> &'static [u8] {
        if self.pending == Some(PendingSource::Refloat) {
            self.phase = self.phase.on_miss();
        }
        match self.phase {
            LinkPhase::VescFallback { remaining } => {
                self.phase = if remaining > 1 {
                    LinkPhase::VescFallback {
                        remaining: remaining - 1,
                    }
                } else {
                    LinkPhase::Refloat {
                        identified: false,
                        misses: REFLOAT_MAX_MISSES,
                    }
                };
                self.pending = Some(PendingSource::Vesc);
                &VALUES_SETUP_SELECTIVE_REQUEST_FRAME
            }
            LinkPhase::Refloat {
                identified: true, ..
            } => {
                self.pending = Some(PendingSource::Refloat);
                &const { encode_lcm_poll_frame::<8>(b"") }
            }
            LinkPhase::Refloat {
                identified: false, ..
            } => {
                self.pending = Some(PendingSource::Refloat);
                identify_frame
            }
        }
    }

    fn accept_source(
        &mut self,
        source: PendingSource,
        disabled: bool,
        vesc_battery_pct: u8,
    ) -> Result<(), Error> {
        if self.pending != Some(source) {
            return Err(Error::Unexpected);
        }
        self.pending = None;
        self.last_vesc_battery_pct = vesc_battery_pct;
        if disabled {
            self.phase = LinkPhase::VescFallback {
                remaining: VESC_FALLBACK_SLOTS,
            };
        } else if source == PendingSource::Refloat {
            self.phase = LinkPhase::Refloat {
                identified: true,
                misses: 0,
            };
        }
        Ok(())
    }
}

/// Compact 1-byte outcome of [`Link::receive_body_into`], avoiding a 28-byte
/// `Result<Option<Telemetry>, Error>` sret copy on Cortex-M0.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveStatus {
    /// A valid telemetry sample was written into `out`.
    Sample = 0,
    /// Refloat reported `Disabled`; `out` was cleared to `None`.
    Disabled = 1,
    /// Payload was invalid or unexpected; `out` was left untouched.
    Error = 2,
}

impl Link {
    /// Decode one verified short-frame payload directly into `out`, returning a
    /// 1-byte [`ReceiveStatus`] without copying [`Telemetry`] across the ABI boundary.
    #[inline(always)]
    pub fn receive_body_into(&mut self, body: &[u8], out: &mut Option<Telemetry>) -> ReceiveStatus {
        match self.receive_body(body) {
            Ok(Some(sample)) => {
                *out = Some(sample);
                ReceiveStatus::Sample
            }
            Ok(None) => {
                *out = None;
                ReceiveStatus::Disabled
            }
            Err(_) => ReceiveStatus::Error,
        }
    }

    /// Accept one matching short-frame payload whose framing and CRC-16 were
    /// already verified by the caller.
    #[inline(always)]
    pub fn receive_body(&mut self, body: &[u8]) -> Result<Option<Telemetry>, Error> {
        let (source, disabled, vesc_battery_pct, telemetry) = match body.first() {
            #[cfg(not(target_os = "none"))]
            Some(&COMM_GET_VALUES) => (
                PendingSource::Vesc,
                false,
                NO_VESC_BATTERY_PCT,
                Some(decode_values(body)?),
            ),
            Some(&COMM_GET_VALUES_SETUP_SELECTIVE) => {
                let (sample, battery_pct) = decode_values_selective(body)?;
                let raw_pct = battery_pct.map_or(NO_VESC_BATTERY_PCT, Percent::get);
                (PendingSource::Vesc, false, raw_pct, Some(sample))
            }
            _ => match decode_lcm_poll_payload(body).map_err(|_| Error::Payload)? {
                LcmPollReply::Disabled => (PendingSource::Refloat, true, NO_VESC_BATTERY_PCT, None),
                LcmPollReply::Active(sample) => (
                    PendingSource::Refloat,
                    false,
                    NO_VESC_BATTERY_PCT,
                    Some(telemetry_from_refloat(&sample)),
                ),
            },
        };
        self.accept_source(source, disabled, vesc_battery_pct)?;
        Ok(telemetry)
    }

    /// Accept one matching reply. A corrupt packet leaves the slot pending.
    #[inline(never)]
    pub fn receive(&mut self, frame: &[u8]) -> Result<Option<Telemetry>, Error> {
        self.receive_body(frame_body(frame)?)
    }

    /// Accept one matching reply and report whether it is a parked Refloat
    /// sample that qualifies for guarded shutdown.
    pub fn receive_parked(&mut self, frame: &[u8]) -> Result<bool, Error> {
        Ok(self
            .receive(frame)?
            .as_ref()
            .is_some_and(Telemetry::is_safe_parked_for_shutdown))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refloat_native_shutdown_check_matches_telemetry_for_all_boundaries() {
        for raw_state in 0u8..16 {
            let state = RefloatState::from_nibble(raw_state).expect("state");
            for pad_bits in 0u8..4 {
                let footpad =
                    refloat_protocol::FootpadState::from_wire_id(pad_bits).expect("footpad");
                for handtest in [false, true] {
                    let flags = RefloatFlags {
                        state,
                        footpad,
                        handtest,
                    };
                    let motion = Motion::decode(state, 0).expect("motion");
                    for erpm in [i16::MIN, -11, -10, 0, 10, 11, i16::MAX] {
                        for input_amps in [i16::MIN, -2, -1, 0, 1, 2, i16::MAX] {
                            let expected = is_safe_parked_flags(
                                flags.state,
                                motion,
                                flags.footpad.is_clear(),
                                flags.handtest,
                            ) && u32::from(erpm.unsigned_abs()) <= SHUTDOWN_MAX_ERPM
                                && input_amps.unsigned_abs() <= 1;
                            let sample = Telemetry {
                                source: Source::Refloat {
                                    state: flags.state,
                                    handtest: flags.handtest,
                                    brightness: None,
                                },
                                motion,
                                pads: flags.footpad,
                                fault: None,
                                erpm: i32::from(erpm),
                                input_current: CentiampCurrent::from_centiamps(
                                    i32::from(input_amps) * 100,
                                ),
                                decivolts: Decivolts::try_new(600).unwrap(),
                            };
                            assert_eq!(expected, sample.is_safe_parked_for_shutdown());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn stationary_vesc_shutdown_check_follows_vesc_parked_motion() {
        let parked = Telemetry {
            source: Source::Vesc,
            motion: Motion::Parked { pitch: 0 },
            pads: FootpadState::None,
            fault: None,
            erpm: 0,
            input_current: CentiampCurrent::ZERO,
            decivolts: Decivolts::try_new(600).unwrap(),
        };
        assert!(parked.is_stationary_vesc_for_shutdown());
        assert!(!parked.is_safe_parked_for_shutdown());

        let riding = Telemetry {
            motion: Motion::Riding {
                duty: 10,
                inverted: false,
            },
            ..parked
        };
        assert!(!riding.is_stationary_vesc_for_shutdown());

        let refloat = Telemetry {
            source: Source::Refloat {
                state: RefloatState::FaultStartup,
                handtest: false,
                brightness: None,
            },
            ..parked
        };
        assert!(!refloat.is_stationary_vesc_for_shutdown());
    }
}
