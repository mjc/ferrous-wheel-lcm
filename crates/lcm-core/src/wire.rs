//! Short VESC / Refloat link state machine and telemetry decoder.
//!
//! Refloat wire protocol definitions (`RefloatState`, `LcmFlags`, `LcmMotion`,
//! `COMMAND_LCM_POLL`, `COMMAND_CHARGING_STATE`) live in [`refloat_protocol`].

use core::num::NonZeroU8;
pub use lcm_protocol::crc;
pub use refloat_protocol::{
    Decivolts, FootpadState, LcmBrightness, LcmFlags as RefloatFlags, LcmMotion as Motion, Percent,
    RefloatState,
};
#[cfg(test)]
use refloat_protocol::{LcmPollReply, decode_lcm_poll_payload};
use refloat_protocol::{POLL_FRAME_OVERHEAD, encode_lcm_poll_frame};
use vesc_protocol::comm::{COMM_CUSTOM_APP_DATA, COMM_GET_VALUES_SETUP_SELECTIVE};
use vesc_protocol::telemetry::VALUES_SETUP_LCM_REQUEST_FRAME;
pub use vesc_units::CentiampCurrent;

use crate::anim::BAR_PIXELS;

const UNIVERSAL_LCM_NAME: &[u8] = b"FWLCM_0_1_0\0";
const RGB_LCM_NAME: &[u8] = b"FWLCM_0_1_0+RGB1\0";

/// Unified Refloat identification poll frame used by universal LCM firmware.
pub const UNIVERSAL_LCM_POLL_FRAME: [u8; POLL_FRAME_OVERHEAD + UNIVERSAL_LCM_NAME.len()] =
    encode_lcm_poll_frame(UNIVERSAL_LCM_NAME);
/// Advertise support for the version-one ten-pixel RGB relay during discovery.
pub const RGB_LCM_POLL_FRAME: [u8; POLL_FRAME_OVERHEAD + RGB_LCM_NAME.len()] =
    encode_lcm_poll_frame(RGB_LCM_NAME);
const REFLOAT_LCM_POLL_FRAME: [u8; POLL_FRAME_OVERHEAD] = encode_lcm_poll_frame(b"");

/// ALCM compact `COMM_GET_VALUES_SETUP_SELECTIVE` bitmask (20-byte reply):
/// `curr_in` (3), `duty_now` (4), `rpm` (5), `v_in` (7), `battery_level` (8),
/// and `fault_code` (16).
pub const VALUES_SETUP_SELECTIVE_MASK: u32 = vesc_protocol::telemetry::VALUES_SETUP_LCM_MASK;

/// Pre-sealed short UART frame requesting `COMM_GET_VALUES_SETUP_SELECTIVE` (`51`)
/// with [`VALUES_SETUP_SELECTIVE_MASK`].
pub const VALUES_SETUP_SELECTIVE_REQUEST_FRAME: [u8; VALUES_SETUP_LCM_REQUEST_FRAME.len()] =
    VALUES_SETUP_LCM_REQUEST_FRAME;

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
    /// Generic VESC `COMM_GET_VALUES_SETUP_SELECTIVE` fallback.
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

/// Validate a selective reply, optionally storing its telemetry. A valid
/// frame with an out-of-range battery reading still carries a usable sample.
#[inline(never)]
fn decode_values_selective_into(
    body: &[u8],
    out: Option<&mut Option<Telemetry>>,
) -> Option<Option<Percent>> {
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
    let battery_raw = be_u16(&prefix[SELECTIVE_BATTERY_PERMILLE_RANGE]);
    let raw_pct = if battery_raw <= SELECTIVE_BATTERY_MAX_PERMILLE {
        Percent::try_new(permille_to_percent(battery_raw))
    } else {
        None
    };
    if let Some(slot) = out {
        let input_current = CentiampCurrent::from_centiamps(
            read_be(&prefix[SELECTIVE_INPUT_CENTIAMPS_RANGE]).cast_signed(),
        );
        let erpm = read_be(&prefix[SELECTIVE_ERPM_RANGE]).cast_signed();
        let duty = permille_to_percent(duty_abs);
        *slot = Some(vesc_telemetry(
            duty,
            erpm,
            input_current,
            voltage,
            NonZeroU8::new(prefix[SELECTIVE_FAULT_OFFSET]),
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
    decode_values_selective_into(body, None)
}

/// RGB bytes for every status-bar pixel.
const RGB_PIXELS_LEN: usize = BAR_PIXELS * 3;
/// Sequence byte followed by the pixels.
const RGB_FRAME_LEN: usize = RGB_PIXELS_LEN + 1;
/// `RGB` magic and version byte followed by the frame.
const RGB_RELAY_LEN: usize = 4 + RGB_FRAME_LEN;

/// A borrowed RGB1 sequence byte and ten RGB triples from one Refloat reply.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct RgbRelay<'a>(&'a [u8; RGB_FRAME_LEN]);

impl<'a> RgbRelay<'a> {
    /// Validate a standalone pixel response without advancing the link state.
    /// The RGB1 frame must occupy the entire relay extension.
    #[inline]
    #[must_use]
    pub fn decode(body: &'a [u8]) -> Option<Self> {
        decode_refloat(body, &mut None)?;
        Self::from_validated(body)
    }

    #[inline(never)]
    fn from_validated(body: &'a [u8]) -> Option<Self> {
        // The command byte, callback header, telemetry and brightness precede the relay.
        const RELAY_START: usize = 1 + refloat_protocol::LcmPollTelemetry::WITH_BRIGHTNESS_LEN;
        let tail: &[u8; RGB_RELAY_LEN] = body.get(RELAY_START..)?.try_into().ok()?;
        let [b'R', b'G', b'B', 1, frame @ ..] = tail else {
            return None;
        };
        Some(Self(frame))
    }

    /// Return the sequence number and RGB bytes in wire order.
    #[inline]
    #[must_use]
    pub fn parts(self) -> (u8, &'a [u8; RGB_PIXELS_LEN]) {
        let [seq, pixels @ ..] = self.0;
        (*seq, pixels)
    }
}

fn decode_refloat(body: &[u8], out: &mut Option<Telemetry>) -> Option<()> {
    let (&refloat_protocol::LCM_POLL_HEADER, payload) = body.split_first_chunk()? else {
        return None;
    };
    if payload.is_empty() {
        *out = None;
        return Some(());
    }
    let (fields, tail) = payload.split_first_chunk::<9>()?;
    let brightness = match tail {
        [] => None,
        [riding, idle, status, relay @ ..] => {
            refloat_protocol::Relay::try_new(relay)?;
            Some(LcmBrightness::new(
                Percent::try_new(*riding)?,
                Percent::try_new(*idle)?,
                Percent::try_new(*status)?,
            ))
        }
        _ => return None,
    };
    let flags = RefloatFlags::parse(fields[0]).ok()?;
    let motion = Motion::decode(flags.state, fields[2]).ok()?;
    let decivolts = Decivolts::try_new(be_u16(&fields[7..9]))?;
    *out = Some(Telemetry {
        erpm: i32::from(be_i16(&fields[3..5])),
        input_current: CentiampCurrent::from_centiamps(i32::from(be_i16(&fields[5..7])) * 100),
        motion,
        pads: flags.footpad,
        source: Source::Refloat {
            state: flags.state,
            handtest: flags.handtest,
            brightness,
        },
        decivolts,
        fault: NonZeroU8::new(fields[1]),
    });
    Some(())
}

/// A position in the polling schedule. The two Refloat windows count up
/// on missed replies. The VESC window counts down on requests sent.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Discovery(u8);

impl Discovery {
    const IDENTIFY: Self = Self(0);
    const REPROBE: Self = Self(REFLOAT_MAX_MISSES);
    const REFLOAT: Self = Self(Self::REPROBE.0 + 1);
    const LAST_POLL: Self = Self(Self::REFLOAT.0 + REFLOAT_MAX_MISSES);
    const LAST_VESC: Self = Self(Self::LAST_POLL.0 + 1);
    const FALLBACK: Self = Self(Self::LAST_POLL.0 + VESC_FALLBACK_SLOTS);

    const fn in_fallback(self) -> bool {
        self.0 >= Self::LAST_VESC.0
    }

    fn missed_refloat(self) -> Self {
        match self {
            Self::REPROBE | Self::LAST_POLL => Self::FALLBACK,
            _ => Self(self.0 + 1),
        }
    }

    fn defer_reprobe(&mut self) {
        if *self == Self::LAST_VESC {
            self.0 += 1;
        }
    }

    fn next_request(&mut self) -> UniversalRequest {
        if self.in_fallback() {
            // After fallback, allow a single identification attempt.
            *self = if *self == Self::LAST_VESC {
                Self::REPROBE
            } else {
                Self(self.0 - 1)
            };
            UniversalRequest::VescValues
        } else if self.0 >= Self::REFLOAT.0 {
            UniversalRequest::Refloat
        } else {
            UniversalRequest::IdentifyRefloat
        }
    }
}

/// Wire protocol of the single outstanding request in [`Link`] (`None` = `0`).
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingSource {
    Refloat = 1,
    Vesc = 2,
}

/// Single outstanding request. Start a new slot only after a reply or timeout.
/// Battery readings go straight to the consumer with the reply that carried them.
pub struct Link {
    pending: Option<PendingSource>,
    discovery: Discovery,
}

const _: () = assert!(core::mem::size_of::<Link>() == 2);

impl Default for Link {
    fn default() -> Self {
        Self::new()
    }
}

/// A valid reply to a telemetry poll, borrowing caller-owned sample storage.
pub enum Reply<'a> {
    /// A full reply, including only the battery reading from this poll.
    Sample {
        /// Complete telemetry, available until the sample storage is reused.
        telemetry: &'a mut Telemetry,
        /// Battery percentage from a selective VESC reply.
        battery: Option<Percent>,
        /// RGB1 pixels borrowed from this Refloat reply.
        relay: Option<RgbRelay<'a>>,
    },
    /// A header without telemetry switches the link to VESC fallback.
    Disabled,
}

impl Link {
    /// Start by identifying Refloat, with no request outstanding.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: None,
            discovery: Discovery::IDENTIFY,
        }
    }

    /// Borrow a decoded sample from the supplied slot. Invalid or unexpected
    /// payloads yield no reply, even if the slot still holds an older sample.
    /// The battery percentage belongs to this reply only.
    #[inline]
    pub fn receive<'a>(
        &mut self,
        body: &'a [u8],
        slot: &'a mut Option<Telemetry>,
    ) -> Option<Reply<'a>> {
        let source = self.pending?;
        let reply = match source {
            PendingSource::Refloat => {
                decode_refloat(body, slot)?;
                match slot.as_mut() {
                    Some(telemetry) => Reply::Sample {
                        telemetry,
                        battery: None,
                        relay: RgbRelay::from_validated(body),
                    },
                    None => Reply::Disabled,
                }
            }
            PendingSource::Vesc => {
                let battery = decode_values_selective_into(body, Some(slot))?;
                Reply::Sample {
                    telemetry: slot.as_mut()?,
                    battery,
                    relay: None,
                }
            }
        };
        self.accept_source(source, matches!(reply, Reply::Disabled));
        Some(reply)
    }

    /// Return `true` while the link is in generic VESC fallback mode (already
    /// polling `COMM_GET_VALUES_SETUP_SELECTIVE` on every telemetry slot).
    #[inline(always)]
    #[must_use]
    pub const fn in_vesc_fallback(&self) -> bool {
        self.discovery.in_fallback()
    }

    /// Hold off the periodic Refloat re-probe by one slot while local settings
    /// are open so an unanswered Refloat probe does not drop VESC telemetry and
    /// close the menu early.
    #[inline(always)]
    pub fn defer_refloat_reprobe(&mut self) {
        self.discovery.defer_reprobe();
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
        if self.pending == Some(PendingSource::Refloat) {
            self.discovery = self.discovery.missed_refloat();
        }
        let request = self.discovery.next_request();
        self.pending = Some(match request {
            UniversalRequest::VescValues => PendingSource::Vesc,
            UniversalRequest::IdentifyRefloat | UniversalRequest::Refloat => PendingSource::Refloat,
        });
        request
    }

    fn accept_source(&mut self, source: PendingSource, disabled: bool) {
        self.pending = None;
        if disabled {
            self.discovery = Discovery::FALLBACK;
        } else if source == PendingSource::Refloat {
            self.discovery = Discovery::REFLOAT;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use refloat_protocol::lcm::{MAX_BRIGHTNESS_PCT, MAX_PARKED_PITCH_DEG, MAX_RIDING_DUTY_PCT};
    use refloat_protocol::{LCM_POLL_APP_HEADER, LCM_POLL_HEADER, MAX_LCM_PAYLOAD_LENGTH};

    #[test]
    fn parked_vesc_samples_cannot_open_the_menu() {
        let parked = Telemetry {
            source: Source::Refloat {
                state: RefloatState::FaultStartup,
                handtest: false,
                brightness: None,
            },
            motion: Motion::Parked { pitch: 0 },
            pads: FootpadState::None,
            fault: None,
            erpm: 0,
            input_current: CentiampCurrent::ZERO,
            decivolts: Decivolts::try_new(600).unwrap(),
        };
        assert!(parked.is_stationary_for_menu());

        let vesc = Telemetry {
            source: Source::Vesc,
            ..parked
        };
        assert!(!vesc.is_stationary_for_menu());
    }

    #[test]
    fn decode_refloat_matches_refloat_protocol_across_boundaries() {
        // Three brightness bytes, then the longest allowed relay.
        const MAX_TAIL_LEN: usize = 3 + MAX_LCM_PAYLOAD_LENGTH;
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
            let mut link = Link::new();
            assert_eq!(
                link.request_universal_kind(),
                UniversalRequest::IdentifyRefloat
            );
            let reply = link.receive(body, &mut got);
            match (decode_lcm_poll_payload(body), reply) {
                (Err(_), None) => {
                    assert_eq!(got, sentinel, "error must leave out untouched for {body:?}");
                }
                (Ok(LcmPollReply::Disabled), Some(Reply::Disabled)) => {
                    assert_eq!(got, None, "disabled must clear out for {body:?}");
                    assert!(
                        link.in_vesc_fallback(),
                        "disabled must enter VESC fallback for {body:?}"
                    );
                }
                (
                    Ok(LcmPollReply::Active(sample)),
                    Some(Reply::Sample {
                        telemetry, battery, ..
                    }),
                ) => {
                    assert_eq!(
                        battery, None,
                        "refloat reply carries no VESC battery for {body:?}"
                    );
                    let actual = *telemetry;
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
                (expected, actual) => {
                    panic!(
                        "refloat decode mismatch for {body:?}: expected={expected:?}, got={}",
                        match actual {
                            None => "None",
                            Some(Reply::Disabled) => "Some(Disabled)",
                            Some(Reply::Sample { .. }) => "Some(Sample)",
                        }
                    );
                }
            }
        };

        let [package, command] = LCM_POLL_APP_HEADER;
        // Header / disabled / truncation boundaries.
        check(&[]);
        check(&[COMM_CUSTOM_APP_DATA, package]);
        check(&[COMM_CUSTOM_APP_DATA, package, command - 1]);
        check(&LCM_POLL_HEADER);
        for len in 4..12 {
            let mut buf = [0u8; 12];
            buf[..3].copy_from_slice(&LCM_POLL_HEADER);
            check(&buf[..len]);
        }
        // Reserved bit 6, all states (0..=15), all pads (0..=3), handtest, duty/pitch boundaries.
        for state in 0u8..=15 {
            for pads in 0u8..=3 {
                for handtest in [0u8, 0x80] {
                    for reserved in [0u8, 0x40] {
                        let flags = state | (pads << 4) | reserved | handtest;
                        for motion_byte in [
                            0u8,
                            MAX_RIDING_DUTY_PCT,
                            MAX_RIDING_DUTY_PCT + 1,
                            MAX_PARKED_PITCH_DEG,
                            MAX_PARKED_PITCH_DEG + 1,
                            u8::MAX,
                        ] {
                            let body = [
                                COMM_CUSTOM_APP_DATA,
                                package,
                                command,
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
        for voltage in [
            0u16,
            1,
            Decivolts::MAX_RAW,
            Decivolts::MAX_RAW + 1,
            u16::MAX,
        ] {
            let [vhi, vlo] = voltage.to_be_bytes();
            let body = [
                COMM_CUSTOM_APP_DATA,
                package,
                command,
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
        for tail_len in [0usize, 1, 2, 3, 4, MAX_TAIL_LEN, MAX_TAIL_LEN + 1] {
            let mut buf = [0u8; 12 + MAX_TAIL_LEN + 1];
            buf[..12].copy_from_slice(&[
                COMM_CUSTOM_APP_DATA,
                package,
                command,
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
                buf[14] = MAX_BRIGHTNESS_PCT;
            }
            check(&buf[..12 + tail_len]);
        }
        // Invalid brightness percent values.
        for idx in 12..15 {
            let mut buf = [
                COMM_CUSTOM_APP_DATA,
                package,
                command,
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
            buf[idx] = MAX_BRIGHTNESS_PCT + 1;
            check(&buf);
        }
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
