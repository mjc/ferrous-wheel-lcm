//! Compact persistent lighting preferences encoded with `vesc-protocol` cursors.

use lcm_protocol::settings;
use vesc_protocol::{crc16, wire_enum};

use crate::Percent;
use crate::anim::Effect;

/// Serialized preference record size (including trailing CRC-16/XMODEM).
pub const PREFS_BYTES: usize = 16;
const MAGIC: [u8; 2] = *b"LP";
const VERSION: u8 = 2;

/// EEPROM preference bits for user settings and the latched charge-sense capability.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreferenceFlags(u8);

impl PreferenceFlags {
    const ACTIVE_LOW_CHARGE_SENSE: u8 = 1 << 5;
    const RESERVED: u8 = !(settings::PREF_FLAGS_MASK | Self::ACTIVE_LOW_CHARGE_SENSE);
    const DEFAULT: Self = Self(settings::PREF_FLAGS_MASK);

    /// Decode the EEPROM flags byte, rejecting any reserved bits.
    #[must_use]
    pub const fn try_from_eeprom(raw: u8) -> Option<Self> {
        if raw & Self::RESERVED == 0 {
            Some(Self(raw))
        } else {
            None
        }
    }

    /// Return only the five preference bits visible to remote settings clients.
    #[inline(always)]
    #[must_use]
    pub const fn settings_bits(self) -> u8 {
        self.0 & settings::PREF_FLAGS_MASK
    }

    /// Return whether audible buzzer feedback is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_beep(self) -> bool {
        self.0 & settings::PREF_BEEP != 0
    }

    /// Return whether headlight output is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_headlights(self) -> bool {
        self.0 & settings::PREF_HEADLIGHTS != 0
    }

    /// Return whether status LEDs are enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_status_leds(self) -> bool {
        self.0 & settings::PREF_STATUS_LEDS != 0
    }

    /// Return whether high-duty alerts are enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_duty_alerts(self) -> bool {
        self.0 & settings::PREF_DUTY_ALERTS != 0
    }

    /// Return whether idle auto-shutdown timeout is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn idle_timeout_enabled(self) -> bool {
        self.0 & settings::PREF_IDLE_TIMEOUT != 0
    }

    /// Return whether active-low `PD2` (`CHG_IN`) charge sense is latched.
    #[inline(always)]
    #[must_use]
    pub const fn active_low_charge_sense(self) -> bool {
        self.0 & Self::ACTIVE_LOW_CHARGE_SENSE != 0
    }

    #[inline(always)]
    fn set_bits(&mut self, mask: u8, enabled: bool) -> bool {
        let next = if enabled {
            self.0 | mask
        } else {
            self.0 & !mask
        };
        let changed = self.0 != next;
        self.0 = next;
        changed
    }

    /// Update audible feedback and report whether the flags changed.
    #[inline(always)]
    pub fn set_sound_enabled(&mut self, enabled: bool) -> bool {
        self.set_bits(settings::PREF_BEEP, enabled)
    }

    /// Update headlight output and report whether the flags changed.
    #[inline(always)]
    pub fn set_headlights_enabled(&mut self, enabled: bool) -> bool {
        self.set_bits(settings::PREF_HEADLIGHTS, enabled)
    }

    /// Update status LEDs and report whether the flags changed.
    #[inline(always)]
    pub fn set_status_leds_enabled(&mut self, enabled: bool) -> bool {
        self.set_bits(settings::PREF_STATUS_LEDS, enabled)
    }

    /// Update high-duty alerts and report whether the flags changed.
    #[inline(always)]
    pub fn set_duty_alerts_enabled(&mut self, enabled: bool) -> bool {
        self.set_bits(settings::PREF_DUTY_ALERTS, enabled)
    }

    /// Update idle auto-shutdown and report whether the flags changed.
    #[inline(always)]
    pub fn set_idle_timeout_enabled(&mut self, enabled: bool) -> bool {
        self.set_bits(settings::PREF_IDLE_TIMEOUT, enabled)
    }

    /// Update both headlight output and status LEDs and report whether the flags changed.
    #[inline(always)]
    pub fn set_lights_enabled(&mut self, enabled: bool) -> bool {
        self.set_bits(
            settings::PREF_HEADLIGHTS | settings::PREF_STATUS_LEDS,
            enabled,
        )
    }

    /// Latch the active-low charge-sense capability and report whether it changed.
    #[inline(always)]
    pub fn latch_active_low_charge_sense(&mut self) -> bool {
        self.set_bits(Self::ACTIVE_LOW_CHARGE_SENSE, true)
    }
}

const _: () = assert!(core::mem::size_of::<PreferenceFlags>() == 1);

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
    /// Step brightness one stop without wrapping (`Dim=15%` <-> `Full=100%`).
    ///
    /// Returns `None` when already at the requested end stop.
    #[must_use]
    pub const fn step_clamped(self, brighter: bool) -> Option<Self> {
        match (self, brighter) {
            (Self::Full, true) | (Self::Dim, false) => None,
            (Self::Full, false) => Some(Self::Bright),
            (Self::Bright, true) => Some(Self::Full),
            (Self::Bright, false) => Some(Self::Medium),
            (Self::Medium, true) => Some(Self::Bright),
            (Self::Medium, false) => Some(Self::Dim),
            (Self::Dim, true) => Some(Self::Medium),
        }
    }

    /// Return this preset's brightness.
    #[must_use]
    pub const fn percent(self) -> Percent {
        #[expect(
            clippy::unwrap_used,
            reason = "compile-time literal presets are always in 0..=100"
        )]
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
            if idx == 3 {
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
/// with all six flags packed into a single byte so EEPROM encode/decode avoids
/// bit-packing/unpacking shifts and stack spills on Cortex-M0.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preferences {
    flags: PreferenceFlags,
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
    /// Sensible enabled defaults for a community light module.
    #[must_use]
    pub const fn defaults() -> Self {
        #[expect(
            clippy::unwrap_used,
            reason = "compile-time literal default brightness is always in 0..=100"
        )]
        let status_brightness = Percent::try_new(20).unwrap();
        Self {
            flags: PreferenceFlags::DEFAULT,
            headlight_preset: HeadlightPreset::Full,
            headlight_brightness: Percent::MAX,
            status_brightness,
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
        #[expect(
            clippy::unwrap_used,
            reason = "compile-time literal 0 is always a valid Percent"
        )]
        let zero = Percent::try_new(0).unwrap();
        Self {
            flags: PreferenceFlags(0),
            headlight_preset: HeadlightPreset::Full,
            headlight_brightness: zero,
            status_brightness: zero,
            personal_color_hue: 0,
            duty_alert_pct: DutyAlertThreshold::DEFAULT,
            animations: [Effect::Off; 5],
        }
    }

    /// Restore user defaults, keeping the latched hardware capability, and report any change.
    pub fn reset_user_defaults(&mut self) -> bool {
        let mut next = Self::defaults();
        if self.active_low_charge_sense() {
            next.latch_active_low_charge_sense();
        }
        let changed = *self != next;
        *self = next;
        changed
    }

    /// Return only the five preference bits visible to remote settings clients.
    #[inline(always)]
    #[must_use]
    pub const fn settings_bits(&self) -> u8 {
        self.flags.settings_bits()
    }

    /// Return whether audible buzzer feedback is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_beep(&self) -> bool {
        self.flags.enable_beep()
    }

    /// Return whether headlight output is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_headlights(&self) -> bool {
        self.flags.enable_headlights()
    }

    /// Return whether status LEDs are enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_status_leds(&self) -> bool {
        self.flags.enable_status_leds()
    }

    /// Return whether high-duty alerts are enabled.
    #[inline(always)]
    #[must_use]
    pub const fn enable_duty_alerts(&self) -> bool {
        self.flags.enable_duty_alerts()
    }

    /// Return whether idle auto-shutdown timeout is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn idle_timeout_enabled(&self) -> bool {
        self.flags.idle_timeout_enabled()
    }

    /// Return whether active-low `PD2` (`CHG_IN`) charge sense is latched.
    #[inline(always)]
    #[must_use]
    pub const fn active_low_charge_sense(&self) -> bool {
        self.flags.active_low_charge_sense()
    }

    /// Latch the active-low charge-sense capability and report whether it changed.
    #[inline(always)]
    pub fn latch_active_low_charge_sense(&mut self) -> bool {
        self.flags.latch_active_low_charge_sense()
    }

    /// Return the animation assigned to a slot.
    #[must_use]
    pub fn animation(&self, slot: AnimSlot) -> Effect {
        self.animations[usize::from(slot.id())]
    }

    /// Assign an animation to a slot and report whether it changed.
    #[inline]
    pub fn apply_animation(&mut self, slot: AnimSlot, effect: Effect) -> bool {
        let current = &mut self.animations[usize::from(slot.id())];
        let changed = *current != effect;
        *current = effect;
        changed
    }

    /// Select a headlight preset, synchronize brightness, and report any change.
    pub fn apply_headlight_preset(&mut self, preset: HeadlightPreset) -> bool {
        let preset_changed = self.headlight_preset != preset;
        self.headlight_preset = preset;
        self.apply_headlight_brightness(preset.percent()) | preset_changed
    }

    /// Update manual headlight brightness and report whether it changed.
    #[inline]
    pub fn apply_headlight_brightness(&mut self, brightness: Percent) -> bool {
        let changed = self.headlight_brightness != brightness;
        self.headlight_brightness = brightness;
        changed
    }

    /// Update status brightness and report whether it changed.
    pub fn apply_status_brightness(&mut self, brightness: Percent) -> bool {
        let changed = self.status_brightness != brightness;
        self.status_brightness = brightness;
        changed
    }

    /// Update personal color hue and report whether it changed.
    #[inline]
    pub fn apply_personal_color_hue(&mut self, hue: u8) -> bool {
        let changed = self.personal_color_hue != hue;
        self.personal_color_hue = hue;
        changed
    }

    /// Set the status-bar effect while preserving the `Battery -> Ride: Rainbow`
    /// split, enabling status LEDs unless `Effect::Off` is selected. Report any change.
    pub fn apply_bar_effect(&mut self, effect: Effect) -> bool {
        let idle_changed = self.apply_animation(AnimSlot::Idle, effect);
        let ride_changed = self.apply_animation(
            AnimSlot::Ride,
            if effect == Effect::Battery {
                Effect::Rainbow
            } else {
                effect
            },
        );
        let leds_changed = self.apply_status_leds_enabled(effect != Effect::Off);
        idle_changed | ride_changed | leds_changed
    }

    /// Set the high-duty alert threshold, enable duty alerts, and report any change.
    pub fn apply_duty_alarm(&mut self, threshold: DutyAlertThreshold) -> bool {
        let threshold_changed = self.apply_duty_alert_pct(threshold);
        self.apply_duty_alerts_enabled(true) | threshold_changed
    }

    /// Set only the high-duty alert threshold and report whether it changed.
    #[inline]
    pub fn apply_duty_alert_pct(&mut self, threshold: DutyAlertThreshold) -> bool {
        let changed = self.duty_alert_pct != threshold;
        self.duty_alert_pct = threshold;
        changed
    }

    /// Enable or disable high-duty alerts and report whether they changed.
    #[inline(always)]
    pub fn apply_duty_alerts_enabled(&mut self, enabled: bool) -> bool {
        self.flags.set_duty_alerts_enabled(enabled)
    }

    /// Enable or disable idle auto-shutoff and report whether it changed.
    #[inline(always)]
    pub fn apply_idle_timeout(&mut self, enabled: bool) -> bool {
        self.flags.set_idle_timeout_enabled(enabled)
    }

    /// Enable or disable headlight output and report whether it changed.
    #[inline(always)]
    pub fn apply_headlights_enabled(&mut self, enabled: bool) -> bool {
        self.flags.set_headlights_enabled(enabled)
    }

    /// Enable or disable status LEDs and report whether they changed.
    #[inline(always)]
    pub fn apply_status_leds_enabled(&mut self, enabled: bool) -> bool {
        self.flags.set_status_leds_enabled(enabled)
    }

    /// Update both lights, as on a single click, and report any change.
    #[inline(always)]
    pub fn apply_lights_enabled(&mut self, enabled: bool) -> bool {
        self.flags.set_lights_enabled(enabled)
    }

    /// Enable or disable audible buzzer feedback and report whether it changed.
    #[inline(always)]
    pub fn apply_sound_enabled(&mut self, enabled: bool) -> bool {
        self.flags.set_sound_enabled(enabled)
    }

    /// Encode this record into the fixed-size EEPROM wire representation.
    #[cfg(not(target_os = "none"))]
    #[must_use]
    pub fn encode(&self) -> [u8; PREFS_BYTES] {
        let mut record = [0u8; PREFS_BYTES];
        self.encode_into(&mut record);
        record
    }

    /// Encode this record directly into the fixed-size EEPROM wire representation.
    pub fn encode_into(&self, out: &mut [u8; PREFS_BYTES]) {
        out[0] = MAGIC[0];
        out[1] = MAGIC[1];
        out[2] = VERSION;
        out[3] = self.flags.0;
        out[4] = self.headlight_preset.id();
        out[5] = self.headlight_brightness.get();
        out[6] = self.status_brightness.get();
        out[7] = self.personal_color_hue;
        out[8] = self.duty_alert_pct.get();
        out[9] = self.animations[0].id();
        out[10] = self.animations[1].id();
        out[11] = self.animations[2].id();
        out[12] = self.animations[3].id();
        out[13] = self.animations[4].id();
        let [crc_hi, crc_lo] = crc16(&out[..PREFS_BYTES - 2]).to_be_bytes();
        out[14] = crc_hi;
        out[15] = crc_lo;
    }

    /// Decode a record into `self`, leaving `self` untouched on failure.
    #[must_use]
    pub fn decode_into(&mut self, raw: &[u8; PREFS_BYTES]) -> bool {
        let Some(flags) = PreferenceFlags::try_from_eeprom(raw[3]) else {
            return false;
        };
        if [raw[0], raw[1]] != MAGIC
            || raw[2] != VERSION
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
        let mut animations = [Effect::Off; 5];
        for (slot, &wire_id) in animations.iter_mut().zip(&raw[9..14]) {
            let Some(effect) = Effect::from_wire_id(wire_id) else {
                return false;
            };
            *slot = effect;
        }
        self.flags = flags;
        self.headlight_preset = headlight_preset;
        self.headlight_brightness = headlight_brightness;
        self.status_brightness = status_brightness;
        self.personal_color_hue = raw[7];
        self.duty_alert_pct = duty_alert_pct;
        self.animations = animations;
        true
    }

    /// Decode a record, rejecting unknown versions, invalid animation values, or bad CRC.
    #[cfg(not(target_os = "none"))]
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
        assert!(p.latch_active_low_charge_sense());
        assert!(!p.latch_active_low_charge_sense());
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
    fn eeprom_flag_positions_and_remote_projection() {
        for raw in 0..=u8::MAX {
            let flags = PreferenceFlags::try_from_eeprom(raw);
            assert_eq!(flags.is_some(), raw < 0x40);
            if let Some(flags) = flags {
                assert_eq!(flags.settings_bits(), raw & 0x1f);
                assert_eq!(flags.enable_beep(), raw & 0x01 != 0);
                assert_eq!(flags.enable_headlights(), raw & 0x02 != 0);
                assert_eq!(flags.enable_status_leds(), raw & 0x04 != 0);
                assert_eq!(flags.enable_duty_alerts(), raw & 0x08 != 0);
                assert_eq!(flags.idle_timeout_enabled(), raw & 0x10 != 0);
                assert_eq!(flags.active_low_charge_sense(), raw & 0x20 != 0);
            }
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
        assert_eq!(PREFS_BYTES, 16);
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
