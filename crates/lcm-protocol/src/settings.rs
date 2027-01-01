//! Bounded remote settings wire protocol (`COMM_CUSTOM_APP_DATA`, tag `0xfc`).
//!
//! Frame layout uses standard VESC short framing (`0x02 <len> <payload> <crc16_be> 0x03`):
//! - Request (`9`-byte payload, `14`-byte frame):
//!   `[36, 0xf5, b'P', b'V', 0xfc, 0x10, seq, op, value]`
//! - Response (`16`-byte payload, `21`-byte frame; legacy `15`-byte payload accepted on decode):
//!   `[36, 0xf5, b'P', b'V', 0xfc, 0x11, seq, status, guard_flags, pref_flags,
//!     headlight_preset, headlight_brightness, idle_effect, ride_effect, duty_alert_pct,
//!     personal_color_hue]`

use vesc_protocol::{comm::COMM_CUSTOM_APP_DATA, seal_short_frame, wire_enum};

/// Wire prefix distinguishing settings frames from bootloader (`0x03`) and `ENTER_OTA` (`0xfd`).
pub const FRAME_PREFIX: [u8; 5] = [COMM_CUSTOM_APP_DATA, 0xf5, b'P', b'V', 0xfc];

/// Protocol version encoded in the high nibble of the `kind_ver` byte.
pub const PROTOCOL_VERSION: u8 = 1;
const KIND_REQUEST: u8 = PROTOCOL_VERSION << 4;
const KIND_RESPONSE: u8 = (PROTOCOL_VERSION << 4) | 0x01;

/// Request payload length, excluding short-frame header and trailer.
pub const REQUEST_PAYLOAD_LEN: usize = 9;
/// Complete short-frame length for a settings request.
pub const REQUEST_FRAME_LEN: usize = REQUEST_PAYLOAD_LEN + vesc_protocol::SHORT_FRAME_OVERHEAD;
/// Response payload length, excluding short-frame header and trailer.
pub const RESPONSE_PAYLOAD_LEN: usize = 16;
/// Legacy v0.0.2 response payload length without `personal_color_hue`.
pub const LEGACY_RESPONSE_PAYLOAD_LEN: usize = 15;
/// Complete short-frame length for a settings response.
pub const RESPONSE_FRAME_LEN: usize = RESPONSE_PAYLOAD_LEN + vesc_protocol::SHORT_FRAME_OVERHEAD;

/// Number of headlight brightness presets (`0=Full`, `1=Bright`, `2=Medium`, `3=Dim`).
pub const HEADLIGHT_PRESET_COUNT: u8 = 4;
/// Maximum manual headlight brightness as a percentage.
pub const BRIGHTNESS_MAX_PCT: u8 = 100;
/// Number of status-bar animation effects (`0..=24`).
pub const EFFECT_COUNT: u8 = 25;
/// Legacy pre-removal effect count (`0..=26`, accepted on response decode).
const fn normalize_legacy_effect_id(id: u8) -> u8 {
    match id {
        25 => 23, // pre-removal EddyCurrent
        26 => 24, // pre-removal Weld
        other => other,
    }
}
/// Bit flag on `SetBarEffect` values selecting transient RAM-only preview (`0x80 | id`).
pub const BAR_EFFECT_PREVIEW_FLAG: u8 = 0x80;
/// Sentinel value on `SetBarEffect` clearing any active RAM-only effect/color preview.
pub const BAR_EFFECT_CLEAR_PREVIEW: u8 = 0xff;
/// Configurable duty-alarm stops (percent).
pub const DUTY_ALARM_STOPS: [u8; 4] = [70, 80, 90, 95];
/// Minimum valid duty-alarm threshold on readback.
pub const DUTY_ALARM_MIN: u8 = DUTY_ALARM_STOPS[0];
/// Maximum valid duty-alarm threshold on readback.
pub const DUTY_ALARM_MAX: u8 = DUTY_ALARM_STOPS[3];
/// Mask of defined `pref_flags` bits (bits `0..=4`).
pub const PREF_FLAGS_MASK: u8 = 0x1f;

/// Guard flag: remote writes are currently allowed by all live safety checks.
pub const GUARD_CAN_WRITE: u8 = 1 << 0;
/// Guard flag: telemetry sample is fresh.
pub const GUARD_TELEMETRY_FRESH: u8 = 1 << 1;
/// Guard flag: telemetry indicates a stationary board.
pub const GUARD_STATIONARY: u8 = 1 << 2;
/// Guard flag: board/Refloat is disabled/locked.
pub const GUARD_LOCKED: u8 = 1 << 3;
/// Guard flag: one or both footpads are active.
pub const GUARD_PADS_ACTIVE: u8 = 1 << 4;
/// Guard flag: local button/footpad settings menu is currently open.
pub const GUARD_MENU_ACTIVE: u8 = 1 << 5;
/// Guard flag: active motor or communication fault blocks writes.
pub const GUARD_FAULT_ACTIVE: u8 = 1 << 6;
/// Guard flag: no un-flushed local preference write is pending in RAM.
pub const GUARD_PREFS_SAVED: u8 = 1 << 7;

/// Preference flag: audible buzzer feedback (`FLAG_BEEP`).
pub const PREF_BEEP: u8 = 1 << 0;
/// Preference flag: headlight output (`FLAG_HEADLIGHTS`).
pub const PREF_HEADLIGHTS: u8 = 1 << 1;
/// Preference flag: status LEDs (`FLAG_STATUS_LEDS`).
pub const PREF_STATUS_LEDS: u8 = 1 << 2;
/// Preference flag: high-duty alerts (`FLAG_DUTY_ALERTS`).
pub const PREF_DUTY_ALERTS: u8 = 1 << 3;
/// Preference flag: idle auto-shutoff (`FLAG_IDLE_TIMEOUT`).
pub const PREF_IDLE_TIMEOUT: u8 = 1 << 4;

wire_enum! {
    /// Wire operation identifier for a settings request.
    pub enum SettingsOp {
        /// Read actual board settings and live guard flags.
        Get = 0,
        /// Set headlight preset (`0..=3`), syncing manual brightness.
        SetBrightness = 1,
        /// Set status-bar effect (`0..=24` commit, `0x80 | id` preview, `0xff` clear preview).
        SetBarEffect = 2,
        /// Set duty-alarm stop (`70 | 80 | 90 | 95`), keeping duty alerts enabled.
        SetDutyAlarm = 3,
        /// Set idle auto-shutoff (`0` = off, `1` = on).
        SetIdleTimeout = 4,
        /// Set lights toggle (`0` = off, `1` = on; sets headlights and status LEDs).
        SetLights = 5,
        /// Set audible feedback (`0` = off, `1` = on).
        SetSound = 6,
        /// Set persistent personal color hue (`0..=255`).
        SetPersonalColor = 7,
        /// Preview personal color hue in RAM without persisting (`0..=255`).
        PreviewPersonalColor = 8,
    }
}

wire_enum! {
    /// Authoritative result code returned by the LCM application.
    #[derive(Default)]
    pub enum SettingsStatus {
        /// Read succeeded, or write was applied and verified in mirrored EEPROM.
        #[default]
        Ok = 0,
        /// Write rejected because telemetry is not stationary.
        NotStationary = 1,
        /// Write rejected because telemetry is missing or stale.
        StaleTelemetry = 2,
        /// Write rejected because the board/Refloat is locked.
        Locked = 3,
        /// Write rejected because one or both footpads are active.
        PadsActive = 4,
        /// Write rejected because the local settings menu is open.
        MenuActive = 5,
        /// Write rejected because a fault is active.
        FaultActive = 6,
        /// Request operation or value was rejected as invalid.
        InvalidValue = 7,
        /// EEPROM persistence or verification failed; do not claim saved.
        SaveFailed = 8,
    }
}

/// Validated settings request operation and operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    /// Read current board state without modifying anything.
    Get,
    /// Set headlight preset (`0..=3`).
    SetBrightness(u8),
    /// Set bar effect (`0..=24`).
    SetBarEffect(u8),
    /// Preview bar effect in RAM (`Some(0..=24)`), or clear active previews (`None`).
    PreviewBarEffect(Option<u8>),
    /// Set duty-alarm stop (`70 | 80 | 90 | 95`).
    SetDutyAlarm(u8),
    /// Set idle auto-shutoff enabled.
    SetIdleTimeout(bool),
    /// Set lights (headlights + status LEDs) enabled.
    SetLights(bool),
    /// Set audible feedback enabled.
    SetSound(bool),
    /// Set persistent personal color hue (`0..=255`).
    SetPersonalColor(u8),
    /// Preview personal color hue in RAM without persisting (`0..=255`).
    PreviewPersonalColor(u8),
}

const fn bool_action(op: SettingsOp, value: u8) -> Option<SettingsAction> {
    if value > 1 {
        return None;
    }
    let enabled = value != 0;
    match op {
        SettingsOp::SetIdleTimeout => Some(SettingsAction::SetIdleTimeout(enabled)),
        SettingsOp::SetLights => Some(SettingsAction::SetLights(enabled)),
        SettingsOp::SetSound => Some(SettingsAction::SetSound(enabled)),
        _ => None,
    }
}

impl SettingsAction {
    /// Construct and validate an action from raw `(op, value)` wire bytes.
    #[must_use]
    pub const fn from_raw(op: u8, value: u8) -> Option<Self> {
        match SettingsOp::from_wire_id(op) {
            Some(SettingsOp::Get) => {
                if value == 0 {
                    Some(Self::Get)
                } else {
                    None
                }
            }
            Some(SettingsOp::SetBrightness) => {
                if value < HEADLIGHT_PRESET_COUNT {
                    Some(Self::SetBrightness(value))
                } else {
                    None
                }
            }
            Some(SettingsOp::SetBarEffect) => {
                if value < EFFECT_COUNT {
                    Some(Self::SetBarEffect(value))
                } else if value == BAR_EFFECT_CLEAR_PREVIEW {
                    Some(Self::PreviewBarEffect(None))
                } else if value & BAR_EFFECT_PREVIEW_FLAG != 0
                    && (value & !BAR_EFFECT_PREVIEW_FLAG) < EFFECT_COUNT
                {
                    Some(Self::PreviewBarEffect(Some(
                        value & !BAR_EFFECT_PREVIEW_FLAG,
                    )))
                } else {
                    None
                }
            }
            Some(SettingsOp::SetDutyAlarm) => {
                if is_duty_alarm_stop(value) {
                    Some(Self::SetDutyAlarm(value))
                } else {
                    None
                }
            }
            Some(op @ SettingsOp::SetIdleTimeout)
            | Some(op @ SettingsOp::SetLights)
            | Some(op @ SettingsOp::SetSound) => bool_action(op, value),
            Some(SettingsOp::SetPersonalColor) => Some(Self::SetPersonalColor(value)),
            Some(SettingsOp::PreviewPersonalColor) => Some(Self::PreviewPersonalColor(value)),
            None => None,
        }
    }

    /// Encode this action back into raw `(op, value)` wire bytes.
    #[must_use]
    pub const fn to_raw(self) -> (SettingsOp, u8) {
        match self {
            Self::Get => (SettingsOp::Get, 0),
            Self::SetBrightness(v) => (SettingsOp::SetBrightness, v),
            Self::SetBarEffect(v) => (SettingsOp::SetBarEffect, v),
            Self::PreviewBarEffect(Some(v)) => {
                (SettingsOp::SetBarEffect, v | BAR_EFFECT_PREVIEW_FLAG)
            }
            Self::PreviewBarEffect(None) => (SettingsOp::SetBarEffect, BAR_EFFECT_CLEAR_PREVIEW),
            Self::SetDutyAlarm(v) => (SettingsOp::SetDutyAlarm, v),
            Self::SetIdleTimeout(on) => (SettingsOp::SetIdleTimeout, if on { 1 } else { 0 }),
            Self::SetLights(on) => (SettingsOp::SetLights, if on { 1 } else { 0 }),
            Self::SetSound(on) => (SettingsOp::SetSound, if on { 1 } else { 0 }),
            Self::SetPersonalColor(hue) => (SettingsOp::SetPersonalColor, hue),
            Self::PreviewPersonalColor(hue) => (SettingsOp::PreviewPersonalColor, hue),
        }
    }
}

/// Return whether `pct` is one of the four menu duty-alarm stops.
#[must_use]
pub const fn is_duty_alarm_stop(pct: u8) -> bool {
    pct == DUTY_ALARM_STOPS[0]
        || pct == DUTY_ALARM_STOPS[1]
        || pct == DUTY_ALARM_STOPS[2]
        || pct == DUTY_ALARM_STOPS[3]
}

/// Decoded settings request frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsRequest {
    /// Monotonic request sequence byte echoed in the response.
    pub seq: u8,
    /// Validated operation and operand.
    pub action: SettingsAction,
}

/// Readback snapshot of the board's current settings and live write-gate flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsSnapshot {
    /// Live safety/state flags (`GUARD_*`).
    guard_flags: u8,
    /// User-facing boolean preference bits (`PREF_*`).
    pref_flags: u8,
    /// Headlight preset ID (`0..=3`).
    headlight_preset: u8,
    /// Manual headlight brightness (`0..=100`).
    headlight_brightness: u8,
    /// Idle status-bar effect ID (`0..=24`).
    idle_effect: u8,
    /// Ride status-bar effect ID (`0..=24`).
    ride_effect: u8,
    /// High-duty alert threshold (`70..=95`).
    duty_alert_pct: u8,
    /// Personal color HSV hue (`0..=255`, `0` = default red).
    personal_color_hue: u8,
}

/// Raw settings fields supplied to [`SettingsSnapshot::try_new`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsSnapshotFields {
    /// Live safety/state flags (`GUARD_*`).
    pub guard_flags: u8,
    /// User-facing boolean preference bits (`PREF_*`).
    pub pref_flags: u8,
    /// Headlight preset ID (`0..=3`).
    pub headlight_preset: u8,
    /// Manual headlight brightness (`0..=100`).
    pub headlight_brightness: u8,
    /// Idle status-bar effect ID (`0..=24`).
    pub idle_effect: u8,
    /// Ride status-bar effect ID (`0..=24`).
    pub ride_effect: u8,
    /// High-duty alert threshold (`70..=95`).
    pub duty_alert_pct: u8,
    /// Personal color HSV hue (`0..=255`, `0` = default red).
    pub personal_color_hue: u8,
}

impl Default for SettingsSnapshot {
    fn default() -> Self {
        Self::empty()
    }
}

impl SettingsSnapshot {
    /// Construct the all-off snapshot with the minimum valid duty threshold.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            guard_flags: 0,
            pref_flags: 0,
            headlight_preset: 0,
            headlight_brightness: 0,
            idle_effect: 0,
            ride_effect: 0,
            duty_alert_pct: DUTY_ALARM_MIN,
            personal_color_hue: 0,
        }
    }

    /// Construct a snapshot after checking every field domain.
    #[must_use]
    pub const fn try_new(fields: SettingsSnapshotFields) -> Option<Self> {
        if fields.pref_flags & !PREF_FLAGS_MASK != 0
            || fields.headlight_preset >= HEADLIGHT_PRESET_COUNT
            || fields.headlight_brightness > 100
            || fields.idle_effect >= EFFECT_COUNT
            || fields.ride_effect >= EFFECT_COUNT
            || fields.duty_alert_pct < DUTY_ALARM_MIN
            || fields.duty_alert_pct > DUTY_ALARM_MAX
        {
            return None;
        }
        Some(Self::from_trusted_parts(fields))
    }

    /// Build from values whose domains were established by trusted application types.
    ///
    /// Callers must provide the same domains accepted by [`Self::try_new`]. This
    /// avoids repeating checks when values already come from bounded enums and
    /// preference types in the firmware.
    #[must_use]
    pub const fn from_trusted_parts(fields: SettingsSnapshotFields) -> Self {
        Self {
            guard_flags: fields.guard_flags,
            pref_flags: fields.pref_flags,
            headlight_preset: fields.headlight_preset,
            headlight_brightness: fields.headlight_brightness,
            idle_effect: fields.idle_effect,
            ride_effect: fields.ride_effect,
            duty_alert_pct: fields.duty_alert_pct,
            personal_color_hue: fields.personal_color_hue,
        }
    }

    /// Live safety/state flags (`GUARD_*`).
    #[must_use]
    pub const fn guard_flags(self) -> u8 {
        self.guard_flags
    }
    /// User-facing boolean preference bits (`PREF_*`).
    #[must_use]
    pub const fn pref_flags(self) -> u8 {
        self.pref_flags
    }
    /// Headlight preset ID (`0..=3`).
    #[must_use]
    pub const fn headlight_preset(self) -> u8 {
        self.headlight_preset
    }
    /// Manual headlight brightness (`0..=100`).
    #[must_use]
    pub const fn headlight_brightness(self) -> u8 {
        self.headlight_brightness
    }
    /// Idle status-bar effect ID (`0..=24`).
    #[must_use]
    pub const fn idle_effect(self) -> u8 {
        self.idle_effect
    }
    /// Ride status-bar effect ID (`0..=24`).
    #[must_use]
    pub const fn ride_effect(self) -> u8 {
        self.ride_effect
    }
    /// High-duty alert threshold (`70..=95`).
    #[must_use]
    pub const fn duty_alert_pct(self) -> u8 {
        self.duty_alert_pct
    }
    /// Personal color HSV hue (`0..=255`, `0` = default red).
    #[must_use]
    pub const fn personal_color_hue(self) -> u8 {
        self.personal_color_hue
    }
}

/// Decoded settings response frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsResponse {
    /// Sequence byte echoed from the matching [`SettingsRequest`].
    pub seq: u8,
    /// Authoritative outcome code.
    pub status: SettingsStatus,
    /// Actual board settings and live guard flags at response time.
    pub snapshot: SettingsSnapshot,
}

/// Encode a settings request into a complete VESC short frame.
#[must_use]
pub fn encode_request_into(request: SettingsRequest, out: &mut [u8; REQUEST_FRAME_LEN]) -> bool {
    let (op, value) = request.action.to_raw();
    let [
        _,
        _,
        ref mut p0,
        ref mut p1,
        ref mut p2,
        ref mut p3,
        ref mut p4,
        ref mut kind,
        ref mut seq,
        ref mut op_slot,
        ref mut val_slot,
        _,
        _,
        _,
    ] = *out;
    [*p0, *p1, *p2, *p3, *p4] = FRAME_PREFIX;
    *kind = KIND_REQUEST;
    *seq = request.seq;
    *op_slot = op.id();
    *val_slot = value;
    seal_short_frame(out)
}

/// Three-way outcome of classifying a candidate remote settings request payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodedSettingsRequest {
    /// Payload is not a 9-byte v1 remote settings request frame.
    NotSettings,
    /// Payload matched the settings prefix and version, but `(op, value)` was invalid.
    InvalidValue {
        /// Sequence byte echoed in the `InvalidValue` reply.
        seq: u8,
    },
    /// Validated settings request.
    Valid(SettingsRequest),
}

/// Classify a candidate settings request payload in a single pass without
/// re-checking the 6-byte prefix on invalid operands.
#[must_use]
pub fn classify_request_payload(payload: &[u8]) -> DecodedSettingsRequest {
    let Some(request) = SettingsFrame::parse(payload) else {
        return DecodedSettingsRequest::NotSettings;
    };
    let (seq, action) = request.decode();
    match action {
        Some(action) => DecodedSettingsRequest::Valid(SettingsRequest { seq, action }),
        None => DecodedSettingsRequest::InvalidValue { seq },
    }
}

/// A settings request with a verified length, prefix and kind. An invalid
/// operand still occupies a settings slot and needs a reply with its sequence.
pub struct SettingsFrame {
    seq: u8,
    op: u8,
    value: u8,
}

impl SettingsFrame {
    /// Recognize a request before advancing the slot or handling an operation.
    #[must_use]
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let [a, b, c, d, e, KIND_REQUEST, seq, op, value] = *payload else {
            return None;
        };
        if [a, b, c, d, e] != FRAME_PREFIX {
            return None;
        }
        Some(Self { seq, op, value })
    }

    /// Keep the sequence available even when the operation or value is invalid.
    #[must_use]
    pub const fn decode(self) -> (u8, Option<SettingsAction>) {
        (self.seq, SettingsAction::from_raw(self.op, self.value))
    }
}

/// Decode a settings request payload (excluding short-frame header and trailer).
#[must_use]
pub fn decode_request_payload(payload: &[u8]) -> Option<SettingsRequest> {
    match classify_request_payload(payload) {
        DecodedSettingsRequest::Valid(req) => Some(req),
        DecodedSettingsRequest::NotSettings | DecodedSettingsRequest::InvalidValue { .. } => None,
    }
}

/// Encode a settings response whose snapshot fields were already validated by
/// the caller's typed representation (e.g. `lcm_core::prefs::Preferences`).
///
/// Trust-boundary callers constructing raw [`SettingsSnapshot`] values should
/// use [`encode_response_into`] so domain validation runs before framing.
pub fn encode_response_validated_into(
    response: SettingsResponse,
    out: &mut [u8; RESPONSE_FRAME_LEN],
) {
    encode_response_fields_into(response.seq, response.status, &response.snapshot, out);
}

/// Encode a validated response from its fields without staging a
/// [`SettingsResponse`] value.
pub fn encode_response_fields_into(
    seq: u8,
    status: SettingsStatus,
    snapshot: &SettingsSnapshot,
    out: &mut [u8; RESPONSE_FRAME_LEN],
) {
    let payload = &mut out[2..2 + RESPONSE_PAYLOAD_LEN];
    payload[0] = FRAME_PREFIX[0];
    payload[1] = FRAME_PREFIX[1];
    payload[2] = FRAME_PREFIX[2];
    payload[3] = FRAME_PREFIX[3];
    payload[4] = FRAME_PREFIX[4];
    payload[5] = KIND_RESPONSE;
    payload[6] = seq;
    payload[7] = status.id();
    payload[8] = snapshot.guard_flags();
    payload[9] = snapshot.pref_flags();
    payload[10] = snapshot.headlight_preset();
    payload[11] = snapshot.headlight_brightness();
    payload[12] = snapshot.idle_effect();
    payload[13] = snapshot.ride_effect();
    payload[14] = snapshot.duty_alert_pct();
    payload[15] = snapshot.personal_color_hue();
    let _ = seal_short_frame(out);
}

/// Encode a settings response into a complete VESC short frame.
#[must_use]
pub fn encode_response_into(
    response: SettingsResponse,
    out: &mut [u8; RESPONSE_FRAME_LEN],
) -> bool {
    encode_response_validated_into(response, out);
    true
}

/// Decode a settings response payload (excluding short-frame header and trailer).
/// Accepts both the current 16-byte payload and legacy 15-byte payloads.
#[must_use]
pub fn decode_response_payload(payload: &[u8]) -> Option<SettingsResponse> {
    if payload.len() != RESPONSE_PAYLOAD_LEN && payload.len() != LEGACY_RESPONSE_PAYLOAD_LEN {
        return None;
    }
    if payload[..5] != FRAME_PREFIX || payload[5] != KIND_RESPONSE {
        return None;
    }
    let seq = payload[6];
    let status = SettingsStatus::from_wire_id(payload[7])?;
    let guard_flags = payload[8];
    let pref_flags = payload[9];
    let headlight_preset = payload[10];
    let headlight_brightness = payload[11];
    let idle_effect = normalize_legacy_effect_id(payload[12]);
    let ride_effect = normalize_legacy_effect_id(payload[13]);
    let duty_alert_pct = payload[14];
    let personal_color_hue = if payload.len() == RESPONSE_PAYLOAD_LEN {
        payload[15]
    } else {
        0
    };
    let snapshot = SettingsSnapshot::try_new(SettingsSnapshotFields {
        guard_flags,
        pref_flags,
        headlight_preset,
        headlight_brightness,
        idle_effect,
        ride_effect,
        duty_alert_pct,
        personal_color_hue,
    })?;
    Some(SettingsResponse {
        seq,
        status,
        snapshot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vesc_protocol::parse_short_frame;

    #[test]
    fn golden_response_with_custom_duty_alarm_roundtrips() {
        let resp = SettingsResponse {
            seq: 42,
            status: SettingsStatus::Ok,
            snapshot: SettingsSnapshot::try_new(SettingsSnapshotFields {
                guard_flags: GUARD_CAN_WRITE
                    | GUARD_TELEMETRY_FRESH
                    | GUARD_STATIONARY
                    | GUARD_PREFS_SAVED,
                pref_flags: PREF_BEEP
                    | PREF_HEADLIGHTS
                    | PREF_STATUS_LEDS
                    | PREF_DUTY_ALERTS
                    | PREF_IDLE_TIMEOUT,
                headlight_preset: 1,
                headlight_brightness: 70,
                idle_effect: 2,
                ride_effect: 5,
                duty_alert_pct: 85, // custom EEPROM value remains readable
                personal_color_hue: 142,
            })
            .unwrap_or_default(),
        };
        let mut frame = [0u8; RESPONSE_FRAME_LEN];
        assert!(encode_response_into(resp, &mut frame));
        let payload = parse_short_frame(&frame).unwrap();
        assert_eq!(decode_response_payload(payload), Some(resp));
        assert_eq!(decode_request_payload(payload), None);
        assert_eq!(
            classify_request_payload(payload),
            DecodedSettingsRequest::NotSettings
        );
        let mut bad_req = [0u8; REQUEST_PAYLOAD_LEN];
        bad_req[..5].copy_from_slice(&FRAME_PREFIX);
        bad_req[5] = KIND_REQUEST;
        bad_req[6] = 9;
        bad_req[7] = SettingsOp::SetDutyAlarm.id();
        bad_req[8] = 75;
        assert_eq!(
            classify_request_payload(&bad_req),
            DecodedSettingsRequest::InvalidValue { seq: 9 }
        );

        // Legacy 15-byte response payload still decodes with hue defaulted to 0.
        let legacy_payload = &payload[..LEGACY_RESPONSE_PAYLOAD_LEN];
        let mut expected_legacy = resp;
        expected_legacy.snapshot = SettingsSnapshot::try_new(SettingsSnapshotFields {
            guard_flags: expected_legacy.snapshot.guard_flags(),
            pref_flags: expected_legacy.snapshot.pref_flags(),
            headlight_preset: expected_legacy.snapshot.headlight_preset(),
            headlight_brightness: expected_legacy.snapshot.headlight_brightness(),
            idle_effect: expected_legacy.snapshot.idle_effect(),
            ride_effect: expected_legacy.snapshot.ride_effect(),
            duty_alert_pct: expected_legacy.snapshot.duty_alert_pct(),
            personal_color_hue: 0,
        })
        .unwrap_or_default();
        assert_eq!(
            decode_response_payload(legacy_payload),
            Some(expected_legacy)
        );
    }

    #[test]
    fn settings_frame_requires_exact_header_and_preserves_invalid_sequence() {
        let mut body = [0; REQUEST_PAYLOAD_LEN + 1];
        body[..5].copy_from_slice(&FRAME_PREFIX);
        body[5] = KIND_REQUEST;
        body[6] = 73;
        body[7] = SettingsOp::SetDutyAlarm.id();
        body[8] = 75;
        for len in 0..=body.len() {
            let parsed = SettingsFrame::parse(&body[..len]).map(SettingsFrame::decode);
            assert_eq!(parsed, (len == REQUEST_PAYLOAD_LEN).then_some((73, None)));
        }
        for index in 0..6 {
            let mut corrupt = body;
            corrupt[index] ^= 1;
            assert!(SettingsFrame::parse(&corrupt[..REQUEST_PAYLOAD_LEN]).is_none());
        }
    }

    #[test]
    fn duty_alarm_stop_matches_stops_table() {
        for pct in 0..=u8::MAX {
            assert_eq!(is_duty_alarm_stop(pct), DUTY_ALARM_STOPS.contains(&pct));
        }
    }

    #[test]
    fn frame_prefix_does_not_collide_with_ota_or_enter_ota() {
        assert_ne!(FRAME_PREFIX, crate::update::FRAME_PREFIX);
        assert_ne!(
            parse_short_frame(&crate::update::ENTER_OTA_FRAME).unwrap()[..5],
            FRAME_PREFIX
        );
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
