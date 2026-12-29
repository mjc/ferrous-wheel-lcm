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
use vesc_protocol::comm::COMM_GET_VALUES;
use vesc_protocol::telemetry::{
    VALUES_REQUEST_FRAME, decode_values_view as decode_vesc_values_view,
};

/// Maximum absolute electrical RPM allowed for guarded shutdown.
const SHUTDOWN_MAX_ERPM: u32 = 10;
/// Maximum absolute battery current (centiamps) allowed for guarded shutdown.
const SHUTDOWN_MAX_CENTIAMPS: u32 = 100;
/// Consecutive missed Refloat polls allowed before falling back to `GET_VALUES`.
const REFLOAT_MAX_MISSES: u8 = 2;
/// Number of `GET_VALUES` slots spent before reprobing Refloat.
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
        input_centiamps: i32::from(sample.input_amps()) * 100,
        decivolts: sample.voltage(),
    }
}

/// One complete sample. No pointers into the receive buffer survive decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Telemetry {
    /// Wire format and protocol-specific fields.
    pub source: Source,
    /// State used for display only.
    pub motion: Motion,
    /// Left and right footpad contact state.
    pub pads: FootpadState,
    /// Non-zero motor fault code, or `None` when healthy.
    pub fault: Option<NonZeroU8>,
    /// Electrical RPM.
    pub erpm: i32,
    /// Signed battery current in hundredths of an amp.
    pub input_centiamps: i32,
    /// Validated positive pack voltage in tenths of a volt (`1..=32767`).
    pub decivolts: Decivolts,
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
            && self.input_centiamps.unsigned_abs() <= SHUTDOWN_MAX_CENTIAMPS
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

    /// Return `true` when this sample is a fresh, stationary generic VESC
    /// `GET_VALUES` fallback reading (no Refloat/FOB telemetry present).
    ///
    /// Generic VESC telemetry lacks footpad and balance state, so callers may
    /// use it only for a deliberate manual button-hold shutdown, never for
    /// automatic idle shutdown, menu access, or remote commands.
    #[inline(always)]
    #[must_use]
    pub const fn is_stationary_vesc_for_shutdown(&self) -> bool {
        match self.source {
            Source::Vesc => {
                self.erpm.unsigned_abs() <= SHUTDOWN_MAX_ERPM
                    && self.input_centiamps.unsigned_abs() <= SHUTDOWN_MAX_CENTIAMPS
            }
            Source::Refloat { .. } => false,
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
fn decode_values(body: &[u8]) -> Result<Telemetry, Error> {
    let values = decode_vesc_values_view(body).ok_or(Error::Payload)?;
    let duty = values.duty_percent();
    let voltage = Decivolts::from_wire_i16(values.decivolts()).ok_or(Error::Payload)?;
    let erpm = values.erpm();
    let input_centiamps = values.input_centiamps();
    let motion = if erpm.unsigned_abs() > 100 || input_centiamps.unsigned_abs() > 100 {
        Motion::Riding {
            duty,
            inverted: false,
        }
    } else {
        Motion::Parked { pitch: 0 }
    };
    Ok(Telemetry {
        source: Source::Vesc,
        motion,
        pads: FootpadState::None,
        fault: NonZeroU8::new(values.fault()),
        erpm,
        input_centiamps,
        decivolts: voltage,
    })
}

/// Decode exactly one UART frame. The receive driver must discard partial
/// frames on timeout or overrun. Optional relay bytes never dispatch commands.
pub fn decode(frame: &[u8]) -> Result<Reply, Error> {
    let body = frame_body(frame)?;
    if body.first() == Some(&COMM_GET_VALUES) {
        return decode_values(body).map(Reply::Sample);
    }
    match decode_lcm_poll_payload(body).map_err(|_| Error::Payload)? {
        LcmPollReply::Disabled => Ok(Reply::Disabled),
        LcmPollReply::Active(sample) => Ok(Reply::Sample(telemetry_from_refloat(&sample))),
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
#[derive(Default)]
pub struct Link {
    pending: Option<PendingSource>,
    phase: LinkPhase,
}

impl Link {
    /// Return the next short packet. After three missed polls or a disabled
    /// response, spend 49 slots on `GET_VALUES` before rechecking Refloat.
    pub fn request(&mut self, board: Board) -> &'static [u8] {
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
                &VALUES_REQUEST_FRAME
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
                match board {
                    Board::PintV => &const { encode_lcm_poll_frame::<20>(b"PintV_0_1_0\0") },
                    Board::Xrv => &const { encode_lcm_poll_frame::<18>(b"XRV_0_1_0\0") },
                    Board::Gtv => &const { encode_lcm_poll_frame::<18>(b"GTV_0_1_0\0") },
                    Board::AdvP42a | Board::AdvDg40 => {
                        &const { encode_lcm_poll_frame::<18>(b"ADV_0_1_0\0") }
                    }
                    Board::Adv2 => &const { encode_lcm_poll_frame::<19>(b"ADV2_0_1_0\0") },
                }
            }
        }
    }

    fn accept_source(&mut self, source: PendingSource, disabled: bool) -> Result<(), Error> {
        if self.pending != Some(source) {
            return Err(Error::Unexpected);
        }
        self.pending = None;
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

    /// Accept one matching short-frame payload whose framing and CRC-16 were
    /// already verified by the caller, returning any decoded Refloat relay command.
    #[inline(always)]
    pub fn receive_body_with_relay(
        &mut self,
        body: &[u8],
    ) -> Result<Option<(Telemetry, Option<crate::relay::RelayCommand>)>, Error> {
        if body.first() == Some(&COMM_GET_VALUES) {
            let sample = decode_values(body)?;
            self.accept_source(PendingSource::Vesc, false)?;
            return Ok(Some((sample, None)));
        }
        match decode_lcm_poll_payload(body).map_err(|_| Error::Payload)? {
            LcmPollReply::Disabled => {
                self.accept_source(PendingSource::Refloat, true)?;
                Ok(None)
            }
            LcmPollReply::Active(sample) => {
                self.accept_source(PendingSource::Refloat, false)?;
                let relay = crate::relay::decode_relay_payload(sample.relay().as_bytes());
                Ok(Some((telemetry_from_refloat(&sample), relay)))
            }
        }
    }

    /// Accept one matching short-frame payload whose framing and CRC-16 were
    /// already verified by the caller.
    #[inline(always)]
    pub fn receive_body(&mut self, body: &[u8]) -> Result<Option<Telemetry>, Error> {
        if body.first() == Some(&COMM_GET_VALUES) {
            let sample = decode_values(body)?;
            self.accept_source(PendingSource::Vesc, false)?;
            return Ok(Some(sample));
        }
        match decode_lcm_poll_payload(body).map_err(|_| Error::Payload)? {
            LcmPollReply::Disabled => {
                self.accept_source(PendingSource::Refloat, true)?;
                Ok(None)
            }
            LcmPollReply::Active(sample) => {
                self.accept_source(PendingSource::Refloat, false)?;
                Ok(Some(telemetry_from_refloat(&sample)))
            }
        }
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
                                input_centiamps: i32::from(input_amps) * 100,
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
    fn stationary_vesc_shutdown_check_enforces_erpm_and_current_bounds() {
        for erpm in [i32::MIN, -11, -10, 0, 10, 11, i32::MAX] {
            for input_centiamps in [i32::MIN, -101, -100, 0, 100, 101, i32::MAX] {
                let expected = erpm.unsigned_abs() <= SHUTDOWN_MAX_ERPM
                    && input_centiamps.unsigned_abs() <= SHUTDOWN_MAX_CENTIAMPS;
                let vesc = Telemetry {
                    source: Source::Vesc,
                    motion: Motion::Parked { pitch: 0 },
                    pads: FootpadState::None,
                    fault: None,
                    erpm,
                    input_centiamps,
                    decivolts: Decivolts::try_new(600).unwrap(),
                };
                assert_eq!(
                    vesc.is_stationary_vesc_for_shutdown(),
                    expected,
                    "erpm={erpm} input_centiamps={input_centiamps}"
                );
                assert!(!vesc.is_safe_parked_for_shutdown());

                let refloat = Telemetry {
                    source: Source::Refloat {
                        state: RefloatState::FaultStartup,
                        handtest: false,
                        brightness: None,
                    },
                    ..vesc
                };
                assert!(!refloat.is_stationary_vesc_for_shutdown());
            }
        }
    }
}
