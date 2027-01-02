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
const fn encode_percent(percent: u8) -> EncodedPercent {
    NonZeroU8::new(percent + 1)
}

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

    /// Return `true` when this generic VESC fallback sample is parked.
    ///
    /// Reuses [`Motion::Parked`] (`|erpm| <= 100`, `|input_centiamps| <= 100`)
    /// from the `GET_VALUES` decoder so Thumb-1 avoids duplicate range checks.
    /// The broader parked predicate supplies telemetry evidence only for manual
    /// button-hold shutdown. Firmware local controls use fresh parked VESC
    /// telemetry at exactly `0` ERPM together with local ADC footpad state.
    /// Guarded OTA additionally requires clear footpads.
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

/// A borrowed RGB1 sequence byte and ten RGB triples from one Refloat reply.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct RgbRelay<'a>(&'a [u8; 31]);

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
        // The poll header, telemetry and three brightness fields precede the relay.
        const RELAY_START: usize = refloat_protocol::LCM_POLL_HEADER.len() + 9 + 3;
        let tail: &[u8; 35] = body.get(RELAY_START..)?.try_into().ok()?;
        let [b'R', b'G', b'B', 1, frame @ ..] = tail else {
            return None;
        };
        Some(Self(frame))
    }

    /// Return the sequence number and RGB bytes in wire order.
    #[inline]
    #[must_use]
    pub fn parts(self) -> (u8, &'a [u8; 30]) {
        let [seq, pixels @ ..] = self.0;
        (*seq, pixels)
    }
}

/// Validate a standalone pixel response without advancing the link state.
/// The RGB1 frame must occupy the entire relay extension.
#[must_use]
pub fn decode_rgb_relay(body: &[u8]) -> Option<(u8, &[u8; 30])> {
    RgbRelay::decode(body).map(RgbRelay::parts)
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
/// The default link remembers battery percentage. [`Link::streaming`] delegates
/// that history to the consumer.
pub struct Link<B = EncodedPercent> {
    pending: Option<PendingSource>,
    discovery: Discovery,
    last_vesc_battery_pct: B,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            pending: None,
            discovery: Discovery::IDENTIFY,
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

impl Link<()> {
    /// Forward battery observations directly to the consumer, with no stored history.
    #[must_use]
    pub const fn streaming() -> Self {
        Self {
            pending: None,
            discovery: Discovery::IDENTIFY,
            last_vesc_battery_pct: (),
        }
    }

    /// Borrow a decoded sample from the supplied slot. Invalid or unexpected
    /// payloads yield no reply, even if the slot still holds an older sample.
    #[inline]
    pub fn receive<'a>(
        &mut self,
        body: &'a [u8],
        slot: &'a mut Option<Telemetry>,
    ) -> Option<Reply<'a>> {
        self.decode(body, slot)
    }

    /// The percentage belongs to this reply only. An invalid or non-VESC reply
    /// cannot replay an old percentage.
    #[inline(always)]
    pub fn receive_sample(
        &mut self,
        body: &[u8],
        out: &mut Option<Telemetry>,
    ) -> (ReceiveStatus, Option<Percent>) {
        match self.receive(body, out) {
            Some(Reply::Sample { battery, .. }) => (ReceiveStatus::Sample, battery),
            Some(Reply::Disabled) => (ReceiveStatus::Disabled, None),
            None => (ReceiveStatus::Error, None),
        }
    }
}

const _: () = assert!(core::mem::size_of::<Link<()>>() == 2);

impl<B> Link<B> {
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
        match self.decode(body, out) {
            Some(Reply::Sample { battery, .. }) => {
                self.last_vesc_battery_pct = battery.and_then(|pct| encode_percent(pct.get()));
                ReceiveStatus::Sample
            }
            Some(Reply::Disabled) => {
                self.last_vesc_battery_pct = None;
                ReceiveStatus::Disabled
            }
            None => ReceiveStatus::Error,
        }
    }
}

impl<B> Link<B> {
    #[inline]
    fn decode<'a>(&mut self, body: &'a [u8], slot: &'a mut Option<Telemetry>) -> Option<Reply<'a>> {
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
            PendingSource::Vesc => match body.first()? {
                #[cfg(not(target_os = "none"))]
                &COMM_GET_VALUES => Reply::Sample {
                    telemetry: slot.insert(decode_values(body)?),
                    battery: None,
                    relay: None,
                },
                _ => {
                    let battery = decode_values_selective_into(body, Some(slot))?;
                    Reply::Sample {
                        telemetry: slot.as_mut()?,
                        battery,
                        relay: None,
                    }
                }
            },
        };
        self.accept_source(source, matches!(reply, Reply::Disabled));
        Some(reply)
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
    fn decode_refloat_matches_refloat_protocol_across_boundaries() {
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
            let mut link = Link::streaming();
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
