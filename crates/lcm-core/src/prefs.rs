//! Compact persistent lighting preferences encoded with `vesc-protocol` cursors.

use lcm_protocol::settings;
use vesc_protocol::{crc16, wire_enum};

use crate::Percent;
use crate::anim::Effect;

/// Serialized preference record size (including trailing CRC-16/XMODEM).
pub const PREFS_BYTES: usize = 16;
const MAGIC: [u8; 2] = *b"LP";
const VERSION: u8 = 2;
const DEFAULT_FLAGS: u8 = Preferences::FLAG_BEEP
    | Preferences::FLAG_HEADLIGHTS
    | Preferences::FLAG_STATUS_LEDS
    | Preferences::FLAG_DUTY_ALERTS
    | Preferences::FLAG_IDLE_TIMEOUT;
const RESERVED_FLAGS_MASK: u8 = !(DEFAULT_FLAGS | Preferences::FLAG_ACTIVE_LOW_CHG_SENSE);
/// Step size used for continuous config-mode brightness adjustment.
const BRIGHTNESS_STEP_PCT: u8 = 5;

#[inline(always)]
const fn step_percent(current: Percent, increment: bool) -> Percent {
    let raw = current.get();
    let next = if increment {
        let sum = raw.saturating_add(BRIGHTNESS_STEP_PCT);
        if sum > Percent::MAX.get() {
            Percent::MAX.get()
        } else {
            sum
        }
    } else {
        raw.saturating_sub(BRIGHTNESS_STEP_PCT)
    };
    match Percent::try_new(next) {
        Some(percent) => percent,
        None => current,
    }
}

wire_enum! {
    /// Headlight brightness presets in EEPROM order.
    #[derive(Default)]
    pub enum HeadlightPreset {
        /// 100 percent.
        #[default]
        Full = 0,
        /// 70 percent.
        Bright = 1,
        /// 40 percent.
        Medium = 2,
        /// 15 percent.
        Dim = 3,
    }
}

impl HeadlightPreset {
    /// Advance one preset, wrapping at the dimmest setting.
    #[must_use]
    pub const fn next(self) -> Self {
        match Self::from_wire_id(self.id().wrapping_add(1) & 3) {
            Some(preset) => preset,
            None => Self::Full,
        }
    }

    /// Go back one preset, wrapping at full brightness.
    #[must_use]
    pub const fn prev(self) -> Self {
        match Self::from_wire_id(self.id().wrapping_sub(1) & 3) {
            Some(preset) => preset,
            None => Self::Full,
        }
    }

    /// Step brightness one stop without wrapping (`Dim=15%` <-> `Full=100%`).
    ///
    /// Returns `None` when already at the requested end stop.
    #[must_use]
    pub const fn step_clamped(self, brighter: bool) -> Option<Self> {
        let id = self.id();
        let next = if brighter {
            if id == 0 {
                return None;
            }
            id - 1
        } else {
            if id >= 3 {
                return None;
            }
            id + 1
        };
        Self::from_wire_id(next)
    }

    /// Return this preset's brightness.
    #[must_use]
    pub const fn percent(self) -> Percent {
        match self {
            Self::Full => Percent::MAX,
            Self::Bright => Percent::try_new(70).unwrap(),
            Self::Medium => Percent::try_new(40).unwrap(),
            Self::Dim => Percent::try_new(15).unwrap(),
        }
    }
}

/// Validated high-duty alert threshold (`70..=95` percent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DutyAlertThreshold(u8);

impl DutyAlertThreshold {
    /// Configurable on-board duty alarm stops (`70%`, `80%`, `90%`, `95%`).
    pub const STOPS: [u8; 4] = settings::DUTY_ALARM_STOPS;
    /// Default threshold (70 percent).
    pub const DEFAULT: Self = Self(70);

    /// Construct a threshold from 70 through 95 percent.
    #[must_use]
    pub const fn try_new(value: u8) -> Option<Self> {
        if value >= settings::DUTY_ALARM_MIN && value <= settings::DUTY_ALARM_MAX {
            Some(Self(value))
        } else {
            None
        }
    }

    /// Return the threshold percentage.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    /// Map this threshold onto the nearest `0..=3` stop index (`70/80/90/95%`).
    #[must_use]
    pub const fn stop_index(self) -> u8 {
        (if self.0 >= 80 { 1 } else { 0 })
            + (if self.0 >= 90 { 1 } else { 0 })
            + (if self.0 >= 95 { 1 } else { 0 })
    }

    /// Step to the next clamped stop (`70 <-> 80 <-> 90 <-> 95%`), returning the
    /// updated threshold and `1..=4` pip count, or `None` when already at the limit.
    #[must_use]
    pub const fn step_clamped(self, higher: bool) -> Option<(Self, u8)> {
        let idx = self.stop_index();
        let next = if higher {
            if idx >= 3 {
                return None;
            }
            idx + 1
        } else {
            if idx == 0 {
                return None;
            }
            idx - 1
        };
        let mut bytes = [0u8; core::mem::size_of::<usize>()];
        bytes[0] = next;
        Some((Self(Self::STOPS[usize::from_le_bytes(bytes)]), next + 1))
    }
}

wire_enum! {
    /// Persistent animation context slot.
    pub enum AnimSlot {
        /// Startup animation.
        Boot = 0,
        /// Idle animation.
        Idle = 1,
        /// Riding animation.
        Ride = 2,
        /// Dozing animation.
        Doze = 3,
        /// Shutdown animation.
        Shutdown = 4,
    }
}

/// Persistent lighting, alert, and animation preferences.
///
/// Stored wire-natively (`#[repr(C)]`, 11 bytes matching EEPROM bytes `3..14`)
/// with all six boolean toggles packed into [`Self::flags`] so EEPROM encode/decode
/// avoids bit-packing/unpacking shifts and stack spills on Cortex-M0.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preferences {
    /// Packed option flags matching wire byte 3 (`FLAG_*`).
    pub flags: u8,
    /// Headlight preset, from 0 through 3.
    pub headlight_preset: HeadlightPreset,
    /// Manual headlight brightness, from 0 through 100.
    pub headlight_brightness: Percent,
    /// Status brightness, from 0 through 100.
    pub status_brightness: Percent,
    /// Personal color hue, from 0 through 255.
    pub personal_color_hue: u8,
    /// Duty alert threshold, from 70 through 95 percent.
    pub duty_alert_pct: DutyAlertThreshold,
    /// Effect for boot, idle, ride, doze, and shutdown slots.
    pub animations: [Effect; 5],
}

const _: () = {
    assert!(core::mem::size_of::<Preferences>() == 11);
    assert!(settings::EFFECT_COUNT == Effect::COUNT);
    assert!(settings::HEADLIGHT_PRESET_COUNT == HeadlightPreset::Dim.id() + 1);
};

impl Preferences {
    /// Enable audible feedback (bit 0).
    pub const FLAG_BEEP: u8 = settings::PREF_BEEP;
    /// Enable headlight output (bit 1).
    pub const FLAG_HEADLIGHTS: u8 = settings::PREF_HEADLIGHTS;
    /// Enable status LEDs (bit 2).
    pub const FLAG_STATUS_LEDS: u8 = settings::PREF_STATUS_LEDS;
    /// Enable high duty alerts (bit 3).
    pub const FLAG_DUTY_ALERTS: u8 = settings::PREF_DUTY_ALERTS;
    /// Enable idle timeout behavior (bit 4).
    pub const FLAG_IDLE_TIMEOUT: u8 = settings::PREF_IDLE_TIMEOUT;
    /// Latched hardware capability: `PD2` (`CHG_IN`) has an active-low pull-up (bit 5).
    pub const FLAG_ACTIVE_LOW_CHG_SENSE: u8 = 1 << 5;

    /// Sensible enabled defaults for a community light module.
    #[must_use]
    pub const fn defaults() -> Self {
        Self {
            flags: DEFAULT_FLAGS,
            headlight_preset: HeadlightPreset::Full,
            headlight_brightness: Percent::MAX,
            status_brightness: Percent::try_new(20).unwrap(),
            personal_color_hue: 0,
            duty_alert_pct: DutyAlertThreshold::DEFAULT,
            animations: [
                Effect::Battery,
                Effect::Battery,
                Effect::Rainbow,
                Effect::Breathe,
                Effect::Off,
            ],
        }
    }

    /// Valid minimal placeholder (`duty_alert_pct = 70`, all other bytes `0`)
    /// so `App::new` can zero-init storage before `PrefsStore::load_into`.
    #[must_use]
    pub const fn blank() -> Self {
        Self {
            flags: 0,
            headlight_preset: HeadlightPreset::Full,
            headlight_brightness: Percent::try_new(0).unwrap(),
            status_brightness: Percent::try_new(0).unwrap(),
            personal_color_hue: 0,
            duty_alert_pct: DutyAlertThreshold::DEFAULT,
            animations: [Effect::Off; 5],
        }
    }

    /// Reset all preference fields to [`Self::defaults`] in place, preserving
    /// any latched hardware capability bits (`FLAG_ACTIVE_LOW_CHG_SENSE`).
    pub fn reset_to_defaults(&mut self, preserve_mask: u8) {
        let kept = self.flags & preserve_mask;
        self.flags = DEFAULT_FLAGS | kept;
        self.headlight_preset = HeadlightPreset::Full;
        self.headlight_brightness = Percent::MAX;
        self.status_brightness = const { Percent::try_new(20).unwrap() };
        self.personal_color_hue = 0;
        self.duty_alert_pct = DutyAlertThreshold::DEFAULT;
        self.animations[0] = Effect::Battery;
        self.animations[1] = Effect::Battery;
        self.animations[2] = Effect::Rainbow;
        self.animations[3] = Effect::Breathe;
        self.animations[4] = Effect::Off;
    }

    /// Return whether a `FLAG_*` bit is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn flag(&self, bit: u8) -> bool {
        self.flags & bit != 0
    }

    /// Set or clear a `FLAG_*` bit.
    #[inline(always)]
    pub fn set_flag(&mut self, bit: u8, on: bool) {
        if on {
            self.flags |= bit;
        } else {
            self.flags &= !bit;
        }
    }

    /// Toggle a `FLAG_*` bit and return its new state.
    #[inline(always)]
    pub fn toggle_flag(&mut self, bit: u8) -> bool {
        self.flags ^= bit;
        self.flags & bit != 0
    }

    /// Return whether audible buzzer feedback is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_beep(&self) -> bool {
        self.flag(Self::FLAG_BEEP)
    }

    /// Return whether headlight output is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_headlights(&self) -> bool {
        self.flag(Self::FLAG_HEADLIGHTS)
    }

    /// Return whether status LEDs are enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_status_leds(&self) -> bool {
        self.flag(Self::FLAG_STATUS_LEDS)
    }

    /// Return whether high-duty alerts are enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_duty_alerts(&self) -> bool {
        self.flag(Self::FLAG_DUTY_ALERTS)
    }

    /// Return whether idle auto-shutdown timeout is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn idle_timeout_enabled(&self) -> bool {
        self.flag(Self::FLAG_IDLE_TIMEOUT)
    }

    /// Return whether active-low `PD2` (`CHG_IN`) charge sense is latched.
    #[inline(always)]
    #[must_use]
    pub const fn active_low_charge_sense(&self) -> bool {
        self.flag(Self::FLAG_ACTIVE_LOW_CHG_SENSE)
    }

    /// Return the animation assigned to a slot.
    #[must_use]
    pub fn animation(&self, slot: AnimSlot) -> Effect {
        self.animations[usize::from(slot.id())]
    }

    /// Assign an animation to a slot.
    pub fn set_animation(&mut self, slot: AnimSlot, effect: Effect) {
        self.animations[usize::from(slot.id())] = effect;
    }

    /// Step manual headlight brightness by 5% within `0..=100%`.
    pub fn step_headlight_brightness(&mut self, increment: bool) {
        self.headlight_brightness = step_percent(self.headlight_brightness, increment);
    }

    /// Step status-bar brightness by 5% within `0..=100%`.
    pub fn step_status_brightness(&mut self, increment: bool) {
        self.status_brightness = step_percent(self.status_brightness, increment);
    }

    /// Select a headlight preset and synchronize manual headlight brightness.
    #[inline(always)]
    pub fn apply_headlight_preset(&mut self, preset: HeadlightPreset) {
        self.headlight_preset = preset;
        self.headlight_brightness = preset.percent();
    }

    /// Set the status-bar effect while preserving the `Battery -> Ride: Rainbow`
    /// split and enabling status LEDs unless `Effect::Off` is selected.
    #[inline(always)]
    pub fn apply_bar_effect(&mut self, effect: Effect) {
        self.set_animation(AnimSlot::Idle, effect);
        self.set_animation(
            AnimSlot::Ride,
            if effect == Effect::Battery {
                Effect::Rainbow
            } else {
                effect
            },
        );
        self.set_flag(Self::FLAG_STATUS_LEDS, effect != Effect::Off);
    }

    /// Set the high-duty alert threshold while keeping duty alerts enabled.
    #[inline(always)]
    pub fn apply_duty_alarm(&mut self, threshold: DutyAlertThreshold) {
        self.duty_alert_pct = threshold;
        self.set_flag(Self::FLAG_DUTY_ALERTS, true);
    }

    /// Enable or disable idle auto-shutoff.
    #[inline(always)]
    pub fn apply_idle_timeout(&mut self, enabled: bool) {
        self.set_flag(Self::FLAG_IDLE_TIMEOUT, enabled);
    }

    /// Enable or disable lights (headlights and status LEDs together, matching
    /// the single-click board shortcut).
    #[inline(always)]
    pub fn apply_lights_enabled(&mut self, enabled: bool) {
        self.set_flag(Self::FLAG_HEADLIGHTS, enabled);
        self.set_flag(Self::FLAG_STATUS_LEDS, enabled);
    }

    /// Enable or disable audible buzzer feedback.
    #[inline(always)]
    pub fn apply_sound_enabled(&mut self, enabled: bool) {
        self.set_flag(Self::FLAG_BEEP, enabled);
    }

    /// Encode this record into the fixed-size EEPROM wire representation.
    #[must_use]
    pub fn encode(&self) -> [u8; PREFS_BYTES] {
        let mut record = [
            MAGIC[0],
            MAGIC[1],
            VERSION,
            self.flags,
            self.headlight_preset.id(),
            self.headlight_brightness.get(),
            self.status_brightness.get(),
            self.personal_color_hue,
            self.duty_alert_pct.get(),
            self.animations[0].id(),
            self.animations[1].id(),
            self.animations[2].id(),
            self.animations[3].id(),
            self.animations[4].id(),
            0,
            0,
        ];
        let [crc_hi, crc_lo] = crc16(&record[..PREFS_BYTES - 2]).to_be_bytes();
        record[14] = crc_hi;
        record[15] = crc_lo;
        record
    }

    /// Decode a record into `self`, leaving `self` untouched on failure.
    #[must_use]
    pub fn decode_into(&mut self, raw: &[u8; PREFS_BYTES]) -> bool {
        if [raw[0], raw[1]] != MAGIC
            || raw[2] != VERSION
            || raw[3] & RESERVED_FLAGS_MASK != 0
            || u16::from_be_bytes([raw[14], raw[15]]) != crc16(&raw[..PREFS_BYTES - 2])
        {
            return false;
        }
        let Some(headlight_preset) = HeadlightPreset::from_wire_id(raw[4]) else {
            return false;
        };
        let Some(headlight_brightness) = Percent::try_new(raw[5]) else {
            return false;
        };
        let Some(status_brightness) = Percent::try_new(raw[6]) else {
            return false;
        };
        let Some(duty_alert_pct) = DutyAlertThreshold::try_new(raw[8]) else {
            return false;
        };
        for &wire_id in &raw[9..14] {
            if Effect::from_wire_id(wire_id).is_none() {
                return false;
            }
        }
        self.flags = raw[3];
        self.headlight_preset = headlight_preset;
        self.headlight_brightness = headlight_brightness;
        self.status_brightness = status_brightness;
        self.personal_color_hue = raw[7];
        self.duty_alert_pct = duty_alert_pct;
        for (slot, &wire_id) in self.animations.iter_mut().zip(&raw[9..14]) {
            if let Some(effect) = Effect::from_wire_id(wire_id) {
                *slot = effect;
            }
        }
        true
    }

    /// Decode a record, rejecting unknown versions, invalid animation values, or bad CRC.
    #[must_use]
    pub fn decode(raw: &[u8; PREFS_BYTES]) -> Option<Self> {
        let mut prefs = Self::defaults();
        prefs.decode_into(raw).then_some(prefs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_preserves_its_eeprom_id_and_brightness() {
        for (id, brightness) in [(0, 100), (1, 70), (2, 40), (3, 15)] {
            let preset = HeadlightPreset::try_from(id).unwrap();
            assert_eq!(u8::from(preset), id);
            assert_eq!(preset.percent().get(), brightness);
            assert_eq!(preset.next().prev(), preset);
            assert_eq!(preset.next().id(), (id + 1) % 4);
            let p = Preferences {
                headlight_preset: preset,
                ..Preferences::defaults()
            };
            assert_eq!(Preferences::decode(&p.encode()), Some(p));
        }
        for invalid in 4..=u8::MAX {
            assert!(HeadlightPreset::try_from(invalid).is_err());
        }
    }

    #[test]
    fn defaults_and_roundtrip() {
        let mut p = Preferences::defaults();
        assert!(!p.active_low_charge_sense());
        let b = p.encode();
        assert_eq!(Preferences::decode(&b), Some(p));
        p.set_flag(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE, true);
        assert!(p.active_low_charge_sense());
        assert_eq!(Preferences::decode(&p.encode()), Some(p));
        assert_eq!(Effect::Off.next(), Effect::Solid);
        assert_eq!(Effect::Weld.next(), Effect::Off);
        // Retired legacy IDs remain valid in EEPROM records.
        for retired in [3u8, 5, 8, 11, 14, 15, 18, 19] {
            let mut b = p.encode();
            b[11] = retired;
            let sum = crc16(&b[..14]).to_be_bytes();
            b[14] = sum[0];
            b[15] = sum[1];
            let decoded = Preferences::decode(&b).expect("retired ID must decode");
            assert_eq!(decoded.animation(AnimSlot::Ride).id(), retired);
        }
    }

    #[test]
    fn corruption_and_unknown_values_rejected() {
        let mut b = Preferences::defaults().encode();
        b[5] ^= 1;
        assert_eq!(Preferences::decode(&b), None);
        b = Preferences::defaults().encode();
        b[9] = 255;
        let sum = crc16(&b[..14]).to_be_bytes();
        b[14] = sum[0];
        b[15] = sum[1];
        assert_eq!(Preferences::decode(&b), None);
    }

    #[test]
    fn invalid_domain_values_are_rejected() {
        let mut b = Preferences::defaults().encode();
        for (index, value) in [(4, 4), (5, 101), (6, 101), (8, 69), (8, 96)] {
            b[index] = value;
            let sum = crc16(&b[..14]).to_be_bytes();
            b[14] = sum[0];
            b[15] = sum[1];
            assert_eq!(Preferences::decode(&b), None);
            b = Preferences::defaults().encode();
        }
        assert_eq!(HeadlightPreset::Full.percent().get(), 100);
        assert_eq!(HeadlightPreset::Full.next().prev(), HeadlightPreset::Full);
    }

    #[test]
    fn step_brightness_helpers_move_by_5_and_clamp() {
        let mut p = Preferences::defaults();
        assert_eq!(p.headlight_brightness.get(), 100);
        p.step_headlight_brightness(true);
        assert_eq!(p.headlight_brightness.get(), 100);
        p.step_headlight_brightness(false);
        assert_eq!(p.headlight_brightness.get(), 95);
        p.headlight_brightness = Percent::try_new(3).unwrap();
        p.step_headlight_brightness(false);
        assert_eq!(p.headlight_brightness.get(), 0);
        p.step_headlight_brightness(false);
        assert_eq!(p.headlight_brightness.get(), 0);
        p.headlight_brightness = Percent::try_new(97).unwrap();
        p.step_headlight_brightness(true);
        assert_eq!(p.headlight_brightness.get(), 100);

        assert_eq!(p.status_brightness.get(), 20);
        p.step_status_brightness(true);
        assert_eq!(p.status_brightness.get(), 25);
        p.step_status_brightness(false);
        assert_eq!(p.status_brightness.get(), 20);
        p.status_brightness = Percent::try_new(2).unwrap();
        p.step_status_brightness(false);
        assert_eq!(p.status_brightness.get(), 0);
        p.status_brightness = Percent::try_new(98).unwrap();
        p.step_status_brightness(true);
        assert_eq!(p.status_brightness.get(), 100);

        assert_eq!(PREFS_BYTES, 16);
        assert_eq!(Preferences::decode(&p.encode()), Some(p));
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
