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
pub const VALUES_SETUP_SELECTIVE_MASK: u32 = vesc_protocol::telemetry::VALUES_SETUP_LCM_MASK;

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
/// `battery_level` percentage is active (`1..=101` encode `0..=100%`, so
/// `NO_VESC_BATTERY_PCT` is all-zero).
const NO_VESC_BATTERY_PCT: u8 = 0;

#[inline(always)]
const fn decode_raw_pct(raw: u8) -> Option<Percent> {
    match raw.checked_sub(1) {
        Some(pct) => Percent::try_new(pct),
        None => None,
    }
}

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
/// Field layout (`#[repr(C, align(4))]`) keeps `erpm` (`0..4`), `input_current`
/// (`4..8`), and the 4-byte payload tail of `source` (`12..16`, with its tag at
/// `11`) on 4-byte boundaries so Cortex-M0 uses native `ldr`/`str` instead of
/// `__aeabi_uread4`/`__aeabi_uwrite4`, while staying 20 bytes total.
#[repr(C, align(4))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Telemetry {
    /// Electrical RPM.
    pub erpm: i32,
    /// Signed battery current in hundredths of an amp.
    pub input_current: CentiampCurrent,
    /// State used for display only.
    pub motion: Motion,
    /// Left and right footpad contact state.
    pub pads: FootpadState,
    /// Wire format and protocol-specific fields (tag at 11, 4-byte payload at 12..16).
    pub source: Source,
    /// Validated positive pack voltage in tenths of a volt (`1..=32767`).
    pub decivolts: Decivolts,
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

#[inline(never)]
fn read_be(bytes: &[u8]) -> u32 {
    let mut acc = 0u32;
    for &b in bytes {
        acc = (acc << 8) | u32::from(b);
    }
    acc
}

#[inline(always)]
fn be_u16(bytes: &[u8]) -> u16 {
    (u16::from(bytes[0]) << 8) | u16::from(bytes[1])
}

#[inline(always)]
fn be_i16(bytes: &[u8]) -> i16 {
    be_u16(bytes).cast_signed()
}

/// Core decoder for `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`) writing directly
/// into `out` when provided and returning the raw battery percent (`0..=100` or
/// `NO_VESC_BATTERY_PCT`) on success.
#[inline(never)]
fn decode_values_selective_into(body: &[u8], out: Option<&mut Option<Telemetry>>) -> Option<u8> {
    let prefix = body.first_chunk::<20>()?;
    if prefix[0] != COMM_GET_VALUES_SETUP_SELECTIVE
        || read_be(&prefix[1..5]) != VALUES_SETUP_SELECTIVE_MASK
    {
        return None;
    }
    let duty_abs = be_i16(&prefix[9..11]).unsigned_abs();
    if duty_abs > 1000 {
        return None;
    }
    let voltage = Decivolts::try_new(be_u16(&prefix[15..17]))?;
    let battery_raw = be_u16(&prefix[17..19]);
    let raw_pct = if battery_raw <= 1000 {
        permille_to_percent(battery_raw) + 1
    } else {
        NO_VESC_BATTERY_PCT
    };
    if let Some(slot) = out {
        let input_current = CentiampCurrent::from_centiamps(read_be(&prefix[5..9]).cast_signed());
        let erpm = read_be(&prefix[11..15]).cast_signed();
        let duty = permille_to_percent(duty_abs);
        *slot = Some(vesc_telemetry(
            duty,
            erpm,
            input_current,
            voltage,
            NonZeroU8::new(prefix[19]),
        ));
    }
    Some(raw_pct)
}

/// Validate a `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`) payload and return only
/// its optional `battery_level` percentage without constructing a [`Telemetry`]
/// sample on the stack.
///
/// Returns `None` when the payload is invalid, or `Some(pct)` when valid.
#[must_use]
pub fn decode_values_selective_battery(body: &[u8]) -> Option<Option<Percent>> {
    decode_values_selective_into(body, None).map(decode_raw_pct)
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
pub fn decode_values_selective(body: &[u8]) -> Result<(Telemetry, Option<Percent>), Error> {
    let mut slot = None;
    let raw_pct = decode_values_selective_into(body, Some(&mut slot)).ok_or(Error::Payload)?;
    let telemetry = slot.ok_or(Error::Payload)?;
    Ok((telemetry, decode_raw_pct(raw_pct)))
}

fn decode_refloat_into(body: &[u8], out: &mut Option<Telemetry>) -> ReceiveStatus {
    let [COMM_CUSTOM_APP_DATA, 101, 24, rest @ ..] = body else {
        return ReceiveStatus::Error;
    };
    if rest.is_empty() {
        *out = None;
        return ReceiveStatus::Disabled;
    }
    let Some((head, tail)) = rest.split_first_chunk::<9>() else {
        return ReceiveStatus::Error;
    };
    let raw_flags = head[0];
    if raw_flags & (1 << 6) != 0 {
        return ReceiveStatus::Error;
    }
    let Some(state) = RefloatState::from_nibble(raw_flags & 0x0f) else {
        return ReceiveStatus::Error;
    };
    let Some(pads) = FootpadState::from_wire_id((raw_flags >> 4) & 0b11) else {
        return ReceiveStatus::Error;
    };
    let Ok(motion) = Motion::decode(state, head[2]) else {
        return ReceiveStatus::Error;
    };
    let Some(decivolts) = Decivolts::try_new(be_u16(&head[7..9])) else {
        return ReceiveStatus::Error;
    };
    let brightness = if tail.is_empty() {
        None
    } else {
        let Some((b, relay)) = tail.split_first_chunk::<3>() else {
            return ReceiveStatus::Error;
        };
        if relay.len() > 64 {
            return ReceiveStatus::Error;
        }
        let Some(b0) = Percent::try_new(b[0]) else {
            return ReceiveStatus::Error;
        };
        let Some(b1) = Percent::try_new(b[1]) else {
            return ReceiveStatus::Error;
        };
        let Some(b2) = Percent::try_new(b[2]) else {
            return ReceiveStatus::Error;
        };
        Some(LcmBrightness::new(b0, b1, b2))
    };
    let erpm = i32::from(be_i16(&head[3..5]));
    let input_current = CentiampCurrent::from_centiamps(i32::from(be_i16(&head[5..7])) * 100);
    *out = Some(Telemetry {
        erpm,
        input_current,
        motion,
        pads,
        source: Source::Refloat {
            state,
            handtest: raw_flags & 0x80 != 0,
            brightness,
        },
        decivolts,
        fault: NonZeroU8::new(head[1]),
    });
    ReceiveStatus::Sample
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

/// Compact 1-byte protocol discovery and fallback state for [`Link`]:
/// - `0..=2`: Refloat unidentified with `misses = 0..=2` (all-zero initial state)
/// - `3..=5`: Refloat identified with `misses = 0..=2`
/// - `6..=54`: Generic VESC fallback with `remaining = state - 5` (`1..=49`)
const PHASE_REFLOAT_UNIDENTIFIED: u8 = 0;
const PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS: u8 = PHASE_REFLOAT_UNIDENTIFIED + REFLOAT_MAX_MISSES;
const PHASE_REFLOAT_IDENTIFIED: u8 = PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS + 1;
const PHASE_REFLOAT_IDENTIFIED_MAX_MISS: u8 = PHASE_REFLOAT_IDENTIFIED + REFLOAT_MAX_MISSES;
const PHASE_VESC_FALLBACK_MIN: u8 = PHASE_REFLOAT_IDENTIFIED_MAX_MISS + 1;
const PHASE_VESC_FALLBACK_FULL: u8 = PHASE_VESC_FALLBACK_MIN - 1 + VESC_FALLBACK_SLOTS;

const _: () = {
    assert!(PHASE_REFLOAT_UNIDENTIFIED == 0);
    assert!(PHASE_REFLOAT_IDENTIFIED == 3);
    assert!(PHASE_VESC_FALLBACK_MIN == 6);
    assert!(PHASE_VESC_FALLBACK_FULL == 54);
};

/// Wire protocol of the single outstanding request in [`Link`] (`None` = `0`).
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingSource {
    Refloat = 1,
    Vesc = 2,
}

/// Single outstanding request. Start a new slot only after a reply or timeout.
pub struct Link {
    pending: Option<PendingSource>,
    phase: u8,
    last_vesc_battery_pct: u8,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            pending: None,
            phase: PHASE_REFLOAT_UNIDENTIFIED,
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
        decode_raw_pct(self.last_vesc_battery_pct)
    }

    /// Return `true` while the link is in generic VESC fallback mode (already
    /// polling `COMM_GET_VALUES_SETUP_SELECTIVE` on every telemetry slot).
    #[inline(always)]
    #[must_use]
    pub const fn in_vesc_fallback(&self) -> bool {
        self.phase >= PHASE_VESC_FALLBACK_MIN
    }

    /// Hold off the periodic Refloat re-probe by one slot while local settings
    /// are open so an unanswered Refloat probe does not drop VESC telemetry and
    /// close the menu early.
    #[inline(always)]
    pub fn defer_refloat_reprobe(&mut self) {
        if self.phase == PHASE_VESC_FALLBACK_MIN {
            self.phase = PHASE_VESC_FALLBACK_MIN + 1;
        }
    }

    /// The Update Bridge answers a settings response with selective VESC
    /// telemetry, even when its request displaced a Refloat discovery reply.
    ///
    /// Displacing a Refloat poll for a settings reply does not count as an
    /// unanswered Refloat miss, so consecutive settings requests cannot force
    /// a 3.7 s VESC fallback.
    #[inline(always)]
    pub fn expect_settings_telemetry(&mut self) {
        self.pending = Some(PendingSource::Vesc);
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
    fn account_for_unanswered_refloat(&mut self) {
        if self.pending == Some(PendingSource::Refloat) {
            self.phase = if self.phase == PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS
                || self.phase >= PHASE_REFLOAT_IDENTIFIED_MAX_MISS
            {
                PHASE_VESC_FALLBACK_FULL
            } else {
                self.phase + 1
            };
        }
    }

    #[inline(always)]
    fn request_with(&mut self, identify_frame: &'static [u8]) -> &'static [u8] {
        self.account_for_unanswered_refloat();
        if self.phase >= PHASE_VESC_FALLBACK_MIN {
            self.phase = if self.phase > PHASE_VESC_FALLBACK_MIN {
                self.phase - 1
            } else {
                PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS
            };
            self.pending = Some(PendingSource::Vesc);
            &VALUES_SETUP_SELECTIVE_REQUEST_FRAME
        } else {
            self.pending = Some(PendingSource::Refloat);
            if self.phase >= PHASE_REFLOAT_IDENTIFIED {
                &const { encode_lcm_poll_frame::<8>(b"") }
            } else {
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
            self.phase = PHASE_VESC_FALLBACK_FULL;
        } else if source == PendingSource::Refloat {
            self.phase = PHASE_REFLOAT_IDENTIFIED;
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
        match body.first() {
            #[cfg(not(target_os = "none"))]
            Some(&COMM_GET_VALUES) => match self.receive_body(body) {
                Ok(Some(sample)) => {
                    *out = Some(sample);
                    ReceiveStatus::Sample
                }
                Ok(None) => {
                    *out = None;
                    ReceiveStatus::Disabled
                }
                Err(_) => ReceiveStatus::Error,
            },
            Some(&COMM_GET_VALUES_SETUP_SELECTIVE) => {
                if self.pending != Some(PendingSource::Vesc) {
                    return ReceiveStatus::Error;
                }
                let Some(raw_pct) = decode_values_selective_into(body, Some(out)) else {
                    return ReceiveStatus::Error;
                };
                let _ = self.accept_source(PendingSource::Vesc, false, raw_pct);
                ReceiveStatus::Sample
            }
            _ => {
                if self.pending != Some(PendingSource::Refloat) {
                    return ReceiveStatus::Error;
                }
                let status = decode_refloat_into(body, out);
                match status {
                    ReceiveStatus::Sample => {
                        let _ =
                            self.accept_source(PendingSource::Refloat, false, NO_VESC_BATTERY_PCT);
                    }
                    ReceiveStatus::Disabled => {
                        let _ =
                            self.accept_source(PendingSource::Refloat, true, NO_VESC_BATTERY_PCT);
                    }
                    ReceiveStatus::Error => {}
                }
                status
            }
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
                let raw_pct = battery_pct.map_or(NO_VESC_BATTERY_PCT, |p| p.get() + 1);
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

    #[test]
    fn decode_refloat_into_matches_refloat_protocol_across_boundaries() {
        let check = |body: &[u8]| {
            let mut got = Some(Telemetry {
                source: Source::Vesc,
                motion: Motion::Parked { pitch: 0 },
                pads: FootpadState::None,
                fault: None,
                erpm: 123,
                input_current: CentiampCurrent::from_centiamps(456),
                decivolts: Decivolts::try_new(500).unwrap(),
            });
            let sentinel = got;
            let status = decode_refloat_into(body, &mut got);
            match decode_lcm_poll_payload(body) {
                Err(_) => {
                    assert_eq!(status, ReceiveStatus::Error, "body={body:?}");
                    assert_eq!(got, sentinel, "error must leave out untouched for {body:?}");
                }
                Ok(LcmPollReply::Disabled) => {
                    assert_eq!(status, ReceiveStatus::Disabled, "body={body:?}");
                    assert_eq!(got, None, "disabled must clear out for {body:?}");
                }
                Ok(LcmPollReply::Active(sample)) => {
                    assert_eq!(status, ReceiveStatus::Sample, "body={body:?}");
                    assert_eq!(
                        got,
                        Some(telemetry_from_refloat(&sample)),
                        "mismatch for {body:?}"
                    );
                }
            }
        };

        // Header / disabled / truncation boundaries.
        check(&[]);
        check(&[COMM_CUSTOM_APP_DATA, 101]);
        check(&[COMM_CUSTOM_APP_DATA, 101, 23]);
        check(&[COMM_CUSTOM_APP_DATA, 101, 24]);
        for len in 4..12 {
            let mut buf = [0u8; 12];
            buf[..3].copy_from_slice(&[COMM_CUSTOM_APP_DATA, 101, 24]);
            check(&buf[..len]);
        }
        // Reserved bit 6, all states (0..=15), all pads (0..=3), handtest, duty/pitch boundaries.
        for state in 0u8..=15 {
            for pads in 0u8..=3 {
                for handtest in [0u8, 0x80] {
                    for reserved in [0u8, 0x40] {
                        let flags = state | (pads << 4) | reserved | handtest;
                        for motion_byte in [0u8, 100, 101, 180, 181, 255] {
                            let body = [
                                COMM_CUSTOM_APP_DATA,
                                101,
                                24,
                                flags,
                                2,
                                motion_byte,
                                0xff,
                                0xf6,
                                0x00,
                                0x05,
                                0x02,
                                0x58,
                            ];
                            check(&body);
                        }
                    }
                }
            }
        }
        // Voltage boundaries: 0, 1, 32767, 32768, 65535.
        for voltage in [0u16, 1, 32_767, 32_768, u16::MAX] {
            let [vhi, vlo] = voltage.to_be_bytes();
            let body = [
                COMM_CUSTOM_APP_DATA,
                101,
                24,
                0x01,
                0,
                0,
                0x01,
                0x2c,
                0xff,
                0xfe,
                vhi,
                vlo,
            ];
            check(&body);
        }
        // Tail brightness and relay length boundaries (0, 1, 2, 3, 4, 67, 68).
        for tail_len in [0usize, 1, 2, 3, 4, 67, 68] {
            let mut buf = [0u8; 12 + 68];
            buf[..12].copy_from_slice(&[
                COMM_CUSTOM_APP_DATA,
                101,
                24,
                0x01,
                0,
                0,
                0,
                0,
                0,
                0,
                0x02,
                0x58,
            ]);
            if tail_len >= 3 {
                buf[12] = 0;
                buf[13] = 50;
                buf[14] = 100;
            }
            check(&buf[..12 + tail_len]);
        }
        // Invalid brightness percent values.
        for idx in 12..15 {
            let mut buf = [
                COMM_CUSTOM_APP_DATA,
                101,
                24,
                0x01,
                0,
                0,
                0,
                0,
                0,
                0,
                0x02,
                0x58,
                50,
                50,
                50,
            ];
            buf[idx] = 101;
            check(&buf);
        }
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
