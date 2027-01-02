//! Short VESC / Refloat link state machine and telemetry decoder.
//!
//! Refloat wire protocol definitions (`RefloatState`, `LcmFlags`, `LcmMotion`,
//! `COMMAND_LCM_POLL`, `COMMAND_CHARGING_STATE`) live in [`refloat_protocol`].

use core::num::NonZeroU8;
pub use lcm_protocol::crc;
use refloat_protocol::encode_lcm_poll_frame;
pub use refloat_protocol::{
    Decivolts, FootpadState, LcmBrightness, LcmFlags as RefloatFlags, LcmMotion as Motion, Percent,
    RefloatState,
};
#[cfg(test)]
use refloat_protocol::{LcmPollReply, decode_lcm_poll_payload};
#[cfg(not(target_os = "none"))]
use vesc_protocol::comm::COMM_GET_VALUES;
use vesc_protocol::comm::{COMM_CUSTOM_APP_DATA, COMM_GET_VALUES_SETUP_SELECTIVE};
#[cfg(not(target_os = "none"))]
use vesc_protocol::telemetry::decode_values_view as decode_vesc_values_view;
pub use vesc_units::CentiampCurrent;

/// Unified Refloat identification poll frame used by universal LCM firmware.
pub const UNIVERSAL_LCM_POLL_FRAME: [u8; 20] = encode_lcm_poll_frame::<20>(b"FWLCM_0_1_0\0");
/// Advertise support for the version-one ten-pixel RGB relay during discovery.
pub const RGB_LCM_POLL_FRAME: [u8; 25] = encode_lcm_poll_frame::<25>(b"FWLCM_0_1_0+RGB1\0");
const REFLOAT_LCM_POLL_FRAME: [u8; 8] = encode_lcm_poll_frame::<8>(b"");
const REFLOAT_TELEMETRY_COMMAND: u8 = 101;
const REFLOAT_TELEMETRY_PAYLOAD_LEN: u8 = 24;

/// ALCM compact `COMM_GET_VALUES_SETUP_SELECTIVE` bitmask (20-byte reply):
/// `curr_in` (3), `duty_now` (4), `rpm` (5), `v_in` (7), `battery_level` (8),
/// and `fault_code` (16).
pub const VALUES_SETUP_SELECTIVE_MASK: u32 = vesc_protocol::telemetry::VALUES_SETUP_LCM_MASK;

/// Pre-sealed short UART frame requesting `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`)
/// with [`VALUES_SETUP_SELECTIVE_MASK`].
pub const VALUES_SETUP_SELECTIVE_REQUEST_FRAME: [u8; 10] =
    vesc_protocol::telemetry::VALUES_SETUP_LCM_REQUEST_FRAME;

/// Compact outbound request chosen by the universal Refloat/VESC link state machine.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UniversalRequest {
    /// Ask an unidentified controller to identify itself as Refloat.
    IdentifyRefloat = 1,
    /// Poll an identified Refloat controller.
    Refloat = 2,
    /// Request selective telemetry from a VESC controller.
    VescValues = 3,
}

impl UniversalRequest {
    /// Return the pre-sealed short frame for this request.
    #[inline(always)]
    #[must_use]
    pub const fn frame(self) -> &'static [u8] {
        match self {
            Self::IdentifyRefloat => &UNIVERSAL_LCM_POLL_FRAME,
            Self::Refloat => &REFLOAT_LCM_POLL_FRAME,
            Self::VescValues => &VALUES_SETUP_SELECTIVE_REQUEST_FRAME,
        }
    }
}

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

pub type EncodedPercent = Option<NonZeroU8>;

#[inline(always)]
const fn decode_percent(encoded: EncodedPercent) -> Option<Percent> {
    // Collapse the niche check and offset subtraction into one Thumb-1 compare.
    let raw = match encoded {
        Some(value) => value.get(),
        None => 0,
    };
    match raw.checked_sub(1) {
        Some(pct) => Percent::try_new(pct),
        None => None,
    }
}

/// Maximum absolute electrical RPM allowed for guarded shutdown.
const SHUTDOWN_MAX_ERPM: u32 = 10;
/// Maximum absolute battery current (centiamps) allowed for guarded shutdown.
const SHUTDOWN_MAX_CENTIAMPS: u32 = 100;
/// Maximum absolute electrical RPM considered parked by VESC telemetry.
const PARKED_MAX_ERPM: u32 = 100;
/// Maximum absolute input current considered parked by VESC telemetry (1 A).
pub const PARKED_MAX_INPUT_CENTIAMPS: u32 = 100;
/// Consecutive missed Refloat polls allowed before falling back to VESC setup-selective values.
const REFLOAT_MAX_MISSES: u8 = 2;
/// Number of VESC fallback slots spent before reprobing Refloat.
const VESC_FALLBACK_SLOTS: u8 = 49;

/// Protocol-specific payload carried by a [`Telemetry`] sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source<B = Option<LcmBrightness>> {
    /// External Refloat light-module poll.
    Refloat {
        /// Low four bits of Refloat state.
        state: RefloatState,
        /// Refloat handtest flag.
        handtest: bool,
        /// Validated riding, idle, and status-bar brightness percentages (`0..=100`).
        brightness: B,
    },
    /// Generic VESC `GET_VALUES` fallback.
    Vesc,
}

/// One sample. No pointers into the receive buffer survive decoding.
/// The default parameters describe a complete reply. [`DisplaySample`] drops
/// the three fields consumed at receipt by substituting zero-sized units.
///
/// Full sample layout (`#[repr(C, align(4))]`) keeps `erpm` (`0..4`), `input_current`
/// (`4..8`), and the 4-byte payload tail of `source` (`12..16`, with its tag at
/// `11`) on 4-byte boundaries so Cortex-M0 uses native `ldr`/`str` instead of
/// `__aeabi_uread4`/`__aeabi_uwrite4`, while staying 20 bytes total.
#[repr(C, align(4))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Telemetry<I = CentiampCurrent, V = Decivolts, B = Option<LcmBrightness>> {
    /// Electrical RPM.
    pub erpm: i32,
    /// Signed battery current in hundredths of an amp.
    pub input_current: I,
    /// State used for display only.
    pub motion: Motion,
    /// Left and right footpad contact state.
    pub pads: FootpadState,
    /// Wire format and protocol-specific fields.
    pub source: Source<B>,
    /// Validated positive pack voltage in tenths of a volt (`1..=32767`).
    pub decivolts: V,
    /// Non-zero motor fault code, or `None` when healthy.
    pub fault: Option<NonZeroU8>,
}

/// Display and buzzer history. Current, voltage and brightness have already
/// been consumed by their owners. Unit fields occupy no bytes.
pub type DisplaySample = Telemetry<(), (), ()>;

const _: () = assert!(core::mem::size_of::<Option<DisplaySample>>() == 12);

impl<I, V, B> Telemetry<I, V, B> {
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
}

impl Telemetry {
    /// Retain only data needed between polls. A display sample cannot authorize
    /// a control operation or supply a stale voltage or brightness reading.
    #[must_use]
    pub const fn display_sample(&self) -> DisplaySample {
        DisplaySample {
            erpm: self.erpm,
            motion: self.motion,
            pads: self.pads,
            fault: self.fault,
            input_current: (),
            decivolts: (),
            source: match self.source {
                Source::Vesc => Source::Vesc,
                Source::Refloat {
                    state, handtest, ..
                } => Source::Refloat {
                    state,
                    handtest,
                    brightness: (),
                },
            },
        }
    }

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
        (match self.motion {
            Motion::Parked { .. } => true,
            Motion::Riding { .. } => false,
        }) && state.allows_shutdown()
            && !handtest
            && self.erpm.unsigned_abs() <= SHUTDOWN_MAX_ERPM
            && self.input_current.as_centiamps().unsigned_abs() <= SHUTDOWN_MAX_CENTIAMPS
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

#[inline(always)]
const fn permille_to_percent(permille: u16) -> u8 {
    let [lo, hi] = permille.to_le_bytes();
    vesc_math::scale_ratio_floor::<1, 10, 1_000>(u32::from_le_bytes([lo, hi, 0, 0])).to_le_bytes()
        [0]
}

#[cfg(not(target_os = "none"))]
#[inline(always)]
fn vesc_telemetry(
    duty: u8,
    erpm: i32,
    input_current: CentiampCurrent,
    decivolts: Decivolts,
    fault: Option<NonZeroU8>,
) -> Telemetry {
    let motion = if erpm.unsigned_abs() > PARKED_MAX_ERPM
        || input_current.as_centiamps().unsigned_abs() > PARKED_MAX_INPUT_CENTIAMPS
    {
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

#[cfg(not(target_os = "none"))]
fn decode_values(body: &[u8]) -> Option<Telemetry> {
    let values = decode_vesc_values_view(body)?;
    let voltage = Decivolts::from_wire_i16(values.decivolts())?;
    Some(vesc_telemetry(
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

const SELECTIVE_COMMAND_OFFSET: usize = 0;
const SELECTIVE_MASK_RANGE: core::ops::Range<usize> = 1..5;
const SELECTIVE_INPUT_CENTIAMPS_RANGE: core::ops::Range<usize> = 5..9;
const SELECTIVE_DUTY_PERMILLE_RANGE: core::ops::Range<usize> = 9..11;
const SELECTIVE_ERPM_RANGE: core::ops::Range<usize> = 11..15;
const SELECTIVE_INPUT_DECIVOLTS_RANGE: core::ops::Range<usize> = 15..17;
const SELECTIVE_BATTERY_PERMILLE_RANGE: core::ops::Range<usize> = 17..19;
const SELECTIVE_FAULT_OFFSET: usize = 19;
/// VESC duty values are permille, with 1000 representing 100.0%.
const SELECTIVE_DUTY_MAX_PERMILLE: u16 = 1_000;
/// VESC battery level is permille, with 1000 representing 100.0%.
const SELECTIVE_BATTERY_MAX_PERMILLE: u16 = 1_000;

/// Summary of a validated `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`) slow-slot
/// battery poll, carrying the battery percentage and safety flags without
/// constructing a full [`Telemetry`] sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectiveBatteryPoll {
    /// Decoded VESC battery percentage, if reported within `0..=100%`.
    pub battery: Option<Percent>,
    /// `true` when ERPM, duty, or `|input_current|` exceeds parked limits.
    pub moving_or_loaded: bool,
    /// `true` when the VESC fault code byte is nonzero.
    pub fault: bool,
}

const SELECTIVE_RAW_PCT_MASK: u8 = 0x7f;
const SELECTIVE_RAW_VALID_BIT: u16 = 1 << 7;
const SELECTIVE_RAW_MOVING_BIT: u16 = 1 << 8;
const SELECTIVE_RAW_FAULT_BIT: u16 = 1 << 9;

/// Niche-packed `Option`-friendly result of `decode_values_selective_into`:
/// - bits `0..=6`: `EncodedPercent` (`0` = none, `1..=101` = `pct + 1`)
/// - bit `7`: always `1` (guarantees nonzero niche for `Option<...>`)
/// - bit `8`: moving or loaded
/// - bit `9`: fault nonzero
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectiveBatteryRaw(core::num::NonZeroU16);

impl SelectiveBatteryRaw {
    #[inline(always)]
    const fn raw_pct(self) -> EncodedPercent {
        NonZeroU8::new(self.0.get().to_le_bytes()[0] & SELECTIVE_RAW_PCT_MASK)
    }

    #[inline(always)]
    const fn moving_or_loaded(self) -> bool {
        (self.0.get() & SELECTIVE_RAW_MOVING_BIT) != 0
    }

    #[inline(always)]
    const fn fault(self) -> bool {
        (self.0.get() & SELECTIVE_RAW_FAULT_BIT) != 0
    }
}

/// Core decoder for `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`) writing directly
/// into `out` when provided and returning the raw battery percent (`0..=100`
/// encoded niche percentage) plus safety flags on success.
#[inline(never)]
fn decode_values_selective_into(
    body: &[u8],
    out: Option<&mut Option<Telemetry>>,
) -> Option<SelectiveBatteryRaw> {
    let prefix =
        body.first_chunk::<{ vesc_protocol::telemetry::VALUES_SETUP_LCM_PAYLOAD_LEN }>()?;
    if prefix[SELECTIVE_COMMAND_OFFSET] != COMM_GET_VALUES_SETUP_SELECTIVE
        || read_be(&prefix[SELECTIVE_MASK_RANGE]) != VALUES_SETUP_SELECTIVE_MASK
    {
        return None;
    }
    let duty_abs = be_i16(&prefix[SELECTIVE_DUTY_PERMILLE_RANGE]).unsigned_abs();
    if duty_abs > SELECTIVE_DUTY_MAX_PERMILLE {
        return None;
    }
    let voltage = Decivolts::try_new(be_u16(&prefix[SELECTIVE_INPUT_DECIVOLTS_RANGE]))?;
    let input_current_ca = read_be(&prefix[SELECTIVE_INPUT_CENTIAMPS_RANGE]).cast_signed();
    let erpm = read_be(&prefix[SELECTIVE_ERPM_RANGE]).cast_signed();
    let fault = prefix[SELECTIVE_FAULT_OFFSET];
    let current_over = input_current_ca.unsigned_abs() > PARKED_MAX_INPUT_CENTIAMPS;
    let mut bits = SELECTIVE_RAW_VALID_BIT;
    if (erpm.cast_unsigned() | u32::from(duty_abs)) != 0 || current_over {
        bits |= SELECTIVE_RAW_MOVING_BIT;
    }
    if fault != 0 {
        bits |= SELECTIVE_RAW_FAULT_BIT;
    }
    if let Some(slot) = out {
        let motion = if erpm.unsigned_abs() > PARKED_MAX_ERPM || current_over {
            Motion::Riding {
                duty: permille_to_percent(duty_abs),
                inverted: false,
            }
        } else {
            Motion::Parked { pitch: 0 }
        };
        *slot = Some(Telemetry {
            source: Source::Vesc,
            motion,
            pads: FootpadState::None,
            fault: NonZeroU8::new(fault),
            erpm,
            input_current: CentiampCurrent::from_centiamps(input_current_ca),
            decivolts: voltage,
        });
    }
    let battery_raw = be_u16(&prefix[SELECTIVE_BATTERY_PERMILLE_RANGE]);
    if battery_raw <= SELECTIVE_BATTERY_MAX_PERMILLE {
        bits |= u16::from(permille_to_percent(battery_raw) + 1);
    }
    core::num::NonZeroU16::new(bits).map(SelectiveBatteryRaw)
}

/// Validate a `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`) payload and return its
/// optional `battery_level` percentage alongside motion/load and fault flags,
/// without constructing a [`Telemetry`] sample on the stack.
///
/// Returns `None` when the payload is invalid, or `Some(poll)` when valid.
#[must_use]
pub fn decode_values_selective_battery_poll(body: &[u8]) -> Option<SelectiveBatteryPoll> {
    let raw = decode_values_selective_into(body, None)?;
    Some(SelectiveBatteryPoll {
        battery: decode_percent(raw.raw_pct()),
        moving_or_loaded: raw.moving_or_loaded(),
        fault: raw.fault(),
    })
}

/// Validate a `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`) payload and return only
/// its optional `battery_level` percentage without constructing a [`Telemetry`]
/// sample on the stack.
///
/// Returns `None` when the payload is invalid, or `Some(pct)` when valid.
#[must_use]
pub fn decode_values_selective_battery(body: &[u8]) -> Option<Option<Percent>> {
    decode_values_selective_battery_poll(body).map(|poll| poll.battery)
}

/// Validate a standalone pixel response without advancing the link state.
/// The 15-byte Refloat header includes the three brightness percentages.
/// A frame is the entire relay, never a prefix of some other command.
#[must_use]
pub fn decode_rgb_relay(body: &[u8]) -> Option<(u8, &[u8; 30])> {
    let frame: &[u8; 50] = body.try_into().ok()?;
    let [b'R', b'G', b'B', 1, seq, rgb @ ..] = &frame[15..] else {
        return None;
    };
    let pixels = rgb.try_into().ok()?;
    if decode_refloat_into(body, &mut None) != ReceiveStatus::Sample {
        return None;
    }
    Some((*seq, pixels))
}

fn decode_refloat_into(body: &[u8], out: &mut Option<Telemetry>) -> ReceiveStatus {
    let [
        COMM_CUSTOM_APP_DATA,
        REFLOAT_TELEMETRY_COMMAND,
        REFLOAT_TELEMETRY_PAYLOAD_LEN,
        rest @ ..,
    ] = body
    else {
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
/// The default link remembers battery percentage. [`Link::streaming`] delegates
/// that history to the consumer.
pub struct Link<B = EncodedPercent> {
    pending: Option<PendingSource>,
    phase: u8,
    last_vesc_battery_pct: B,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            pending: None,
            phase: PHASE_REFLOAT_UNIDENTIFIED,
            last_vesc_battery_pct: None,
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
        decode_percent(self.last_vesc_battery_pct)
    }
}

impl Link<()> {
    /// Forward battery observations directly to the consumer, with no stored history.
    #[must_use]
    pub const fn streaming() -> Self {
        Self {
            pending: None,
            phase: PHASE_REFLOAT_UNIDENTIFIED,
            last_vesc_battery_pct: (),
        }
    }

    /// The percentage belongs to this reply only. An invalid or non-VESC reply
    /// cannot replay an old percentage.
    #[inline(always)]
    pub fn receive_sample(
        &mut self,
        body: &[u8],
        out: &mut Option<Telemetry>,
    ) -> (ReceiveStatus, Option<Percent>) {
        let mut battery = None;
        let status = self.decode(body, out, &mut battery);
        (status, decode_percent(battery))
    }
}

const _: () = assert!(core::mem::size_of::<Link<()>>() == 2);

impl<B> Link<B> {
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
    /// After three missed polls or a disabled response, spend 49 slots on
    /// `COMM_GET_VALUES_SETUP_SELECTIVE` before rechecking Refloat.
    pub fn request_universal(&mut self) -> &'static [u8] {
        self.request_universal_kind().frame()
    }

    /// Advance universal link state and return a one-byte outbound request selector.
    #[inline(always)]
    pub fn request_universal_kind(&mut self) -> UniversalRequest {
        self.account_for_unanswered_refloat();
        if self.phase >= PHASE_VESC_FALLBACK_MIN {
            self.phase = if self.phase > PHASE_VESC_FALLBACK_MIN {
                self.phase - 1
            } else {
                PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS
            };
            self.pending = Some(PendingSource::Vesc);
            UniversalRequest::VescValues
        } else {
            self.pending = Some(PendingSource::Refloat);
            if self.phase >= PHASE_REFLOAT_IDENTIFIED {
                UniversalRequest::Refloat
            } else {
                UniversalRequest::IdentifyRefloat
            }
        }
    }

    #[inline(always)]
    fn account_for_unanswered_refloat(&mut self) {
        if self.pending == Some(PendingSource::Refloat) {
            self.phase = if self.phase == PHASE_REFLOAT_UNIDENTIFIED_MAX_MISS
                || self.phase == PHASE_REFLOAT_IDENTIFIED_MAX_MISS
            {
                PHASE_VESC_FALLBACK_FULL
            } else {
                self.phase + 1
            };
        }
    }

    fn accept_source(&mut self, source: PendingSource, disabled: bool) {
        self.pending = None;
        if disabled {
            self.phase = PHASE_VESC_FALLBACK_FULL;
        } else if source == PendingSource::Refloat {
            self.phase = PHASE_REFLOAT_IDENTIFIED;
        }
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
        let mut battery = None;
        let status = self.decode(body, out, &mut battery);
        if status != ReceiveStatus::Error {
            self.last_vesc_battery_pct = battery;
        }
        status
    }
}

impl<B> Link<B> {
    #[inline(always)]
    fn decode(
        &mut self,
        body: &[u8],
        out: &mut Option<Telemetry>,
        battery: &mut EncodedPercent,
    ) -> ReceiveStatus {
        match body.first() {
            #[cfg(not(target_os = "none"))]
            Some(&COMM_GET_VALUES) => {
                if self.pending != Some(PendingSource::Vesc) {
                    return ReceiveStatus::Error;
                }
                let Some(sample) = decode_values(body) else {
                    return ReceiveStatus::Error;
                };
                *out = Some(sample);
                self.accept_source(PendingSource::Vesc, false);
                ReceiveStatus::Sample
            }
            Some(&COMM_GET_VALUES_SETUP_SELECTIVE) => {
                if self.pending != Some(PendingSource::Vesc) {
                    return ReceiveStatus::Error;
                }
                let Some(raw) = decode_values_selective_into(body, Some(out)) else {
                    return ReceiveStatus::Error;
                };
                *battery = raw.raw_pct();
                self.accept_source(PendingSource::Vesc, false);
                ReceiveStatus::Sample
            }
            _ => {
                if self.pending != Some(PendingSource::Refloat) {
                    return ReceiveStatus::Error;
                }
                let status = decode_refloat_into(body, out);
                match status {
                    ReceiveStatus::Sample => {
                        self.accept_source(PendingSource::Refloat, false);
                    }
                    ReceiveStatus::Disabled => {
                        self.accept_source(PendingSource::Refloat, true);
                    }
                    ReceiveStatus::Error => {}
                }
                status
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(!parked.is_stationary_for_menu());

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
                    let actual = got.expect("active decode returns a sample");
                    let flags = sample.flags();
                    assert_eq!(
                        actual.source,
                        Source::Refloat {
                            state: flags.state,
                            handtest: flags.handtest,
                            brightness: sample.brightness(),
                        },
                        "source for {body:?}"
                    );
                    assert_eq!(actual.motion, sample.motion(), "motion for {body:?}");
                    assert_eq!(actual.pads, flags.footpad, "pads for {body:?}");
                    assert_eq!(
                        actual.fault,
                        NonZeroU8::new(sample.fault()),
                        "fault for {body:?}"
                    );
                    assert_eq!(actual.erpm, i32::from(sample.erpm()), "erpm for {body:?}");
                    assert_eq!(
                        actual.input_current,
                        CentiampCurrent::from_centiamps(i32::from(sample.input_amps()) * 100),
                        "current for {body:?}"
                    );
                    assert_eq!(actual.decivolts, sample.voltage(), "voltage for {body:?}");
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
