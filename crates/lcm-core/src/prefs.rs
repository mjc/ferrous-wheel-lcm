//! Compact persistent lighting preferences.
use crate::anim::Effect;
use crate::{Percent, crc};

/// Serialized preference record size (including CRC-16/XMODEM).
pub const PREFS_BYTES: usize = 16;
const MAGIC: [u8; 2] = *b"LP";
const VERSION: u8 = 1;

/// Validated headlight preset index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadlightPreset(u8);
impl HeadlightPreset {
    /// Default preset (100 percent).
    pub const DEFAULT: Self = Self(0);
    /// Construct a preset index from 0 through 3.
    #[must_use]
    pub const fn try_new(value: u8) -> Option<Self> {
        if value <= 3 { Some(Self(value)) } else { None }
    }
    /// Return the preset index.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.0
    }
    /// Advance to the next preset, wrapping at 3.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(if self.0 == 3 { 0 } else { self.0 + 1 })
    }
    /// Return to the previous preset, wrapping at 0.
    #[must_use]
    pub const fn prev(self) -> Self {
        Self(if self.0 == 0 { 3 } else { self.0 - 1 })
    }
    /// Return this preset's brightness.
    #[must_use]
    pub const fn percent(self) -> Percent {
        match self.0 {
            0 => Percent::MAX,
            1 => Percent::try_new(70).unwrap(),
            2 => Percent::try_new(40).unwrap(),
            _ => Percent::try_new(15).unwrap(),
        }
    }
}

/// Validated high-duty alert threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DutyAlertThreshold(u8);
impl DutyAlertThreshold {
    /// Default threshold (90 percent).
    pub const DEFAULT: Self = Self(90);
    /// Construct a threshold from 70 through 95 percent.
    #[must_use]
    pub const fn try_new(value: u8) -> Option<Self> {
        if value >= 70 && value <= 95 {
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
}

/// Persistent animation context slot.
#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
impl AnimSlot {
    /// Decode a persistent animation slot index.
    #[must_use]
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Boot),
            1 => Some(Self::Idle),
            2 => Some(Self::Ride),
            3 => Some(Self::Doze),
            4 => Some(Self::Shutdown),
            _ => None,
        }
    }
    /// Return this slot's array index.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Boot => 0,
            Self::Idle => 1,
            Self::Ride => 2,
            Self::Doze => 3,
            Self::Shutdown => 4,
        }
    }
}

/// Persistent lighting, alert, and animation preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preferences {
    /// Enable audible feedback.
    pub enable_beep: bool,
    /// Enable headlight output.
    pub enable_headlights: bool,
    /// Enable status LEDs.
    pub enable_status_leds: bool,
    /// Enable high duty alerts.
    pub enable_duty_alerts: bool,
    /// Enable idle timeout behavior.
    pub idle_timeout_enabled: bool,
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
impl Preferences {
    /// Sensible enabled defaults for a community light module.
    #[must_use]
    pub const fn defaults() -> Self {
        Self {
            enable_beep: true,
            enable_headlights: true,
            enable_status_leds: true,
            enable_duty_alerts: true,
            idle_timeout_enabled: true,
            headlight_preset: HeadlightPreset::DEFAULT,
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
    /// Return the animation assigned to a slot.
    #[must_use]
    pub const fn animation(&self, slot: AnimSlot) -> Effect {
        self.animations[slot.index()]
    }
    /// Assign an animation to a slot.
    pub fn set_animation(&mut self, slot: AnimSlot, effect: Effect) {
        self.animations[slot.index()] = effect;
    }
    /// Encode this record into the fixed-size EEPROM wire representation.
    pub fn encode_into(&self, out: &mut [u8; PREFS_BYTES]) {
        out[0] = MAGIC[0];
        out[1] = MAGIC[1];
        out[2] = VERSION;
        out[3] = (u8::from(self.enable_beep))
            | (u8::from(self.enable_headlights) << 1)
            | (u8::from(self.enable_status_leds) << 2)
            | (u8::from(self.enable_duty_alerts) << 3)
            | (u8::from(self.idle_timeout_enabled) << 4);
        out[4] = self.headlight_preset.as_u8();
        out[5] = self.headlight_brightness.get();
        out[6] = self.status_brightness.get();
        out[7] = self.personal_color_hue;
        out[8] = self.duty_alert_pct.get();
        let mut i = 0;
        while i < 5 {
            out[9 + i] = self.animations[i].to_u8();
            i += 1;
        }
        let sum = crc(&out[..14]).to_be_bytes();
        out[14] = sum[0];
        out[15] = sum[1];
    }
    /// Decode a record, rejecting unknown versions, invalid animation values, or bad CRC.
    #[must_use]
    pub fn decode(raw: &[u8; PREFS_BYTES]) -> Option<Self> {
        if raw[0] != MAGIC[0]
            || raw[1] != MAGIC[1]
            || raw[2] != VERSION
            || crc(&raw[..14]) != u16::from_be_bytes([raw[14], raw[15]])
        {
            return None;
        }
        if raw[3] & 0xe0 != 0 {
            return None;
        }
        let mut animations = [Effect::Off; 5];
        let mut i = 0;
        while i < 5 {
            animations[i] = Effect::from_u8(raw[9 + i])?;
            i += 1;
        }
        Some(Self {
            enable_beep: raw[3] & 1 != 0,
            enable_headlights: raw[3] & 2 != 0,
            enable_status_leds: raw[3] & 4 != 0,
            enable_duty_alerts: raw[3] & 8 != 0,
            idle_timeout_enabled: raw[3] & 16 != 0,
            headlight_preset: HeadlightPreset::try_new(raw[4])?,
            headlight_brightness: Percent::try_new(raw[5])?,
            status_brightness: Percent::try_new(raw[6])?,
            personal_color_hue: raw[7],
            duty_alert_pct: DutyAlertThreshold::try_new(raw[8])?,
            animations,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_and_roundtrip() {
        let p = Preferences::defaults();
        let mut b = [0; PREFS_BYTES];
        p.encode_into(&mut b);
        assert_eq!(Preferences::decode(&b), Some(p));
        assert_eq!(Effect::Off.next(), Effect::Solid);
        assert_eq!(Effect::Classic.next(), Effect::Off);
    }
    #[test]
    fn corruption_and_unknown_values_rejected() {
        let mut b = [0; PREFS_BYTES];
        Preferences::defaults().encode_into(&mut b);
        b[5] ^= 1;
        assert_eq!(Preferences::decode(&b), None);
        Preferences::defaults().encode_into(&mut b);
        b[9] = 255;
        let sum = crc(&b[..14]).to_be_bytes();
        b[14] = sum[0];
        b[15] = sum[1];
        assert_eq!(Preferences::decode(&b), None);
    }
    #[test]
    fn invalid_domain_values_are_rejected() {
        let mut b = [0; PREFS_BYTES];
        Preferences::defaults().encode_into(&mut b);
        for (index, value) in [(4, 4), (5, 101), (6, 101), (8, 69), (8, 96)] {
            b[index] = value;
            let sum = crc(&b[..14]).to_be_bytes();
            b[14] = sum[0];
            b[15] = sum[1];
            assert_eq!(Preferences::decode(&b), None);
            Preferences::defaults().encode_into(&mut b);
        }
        assert_eq!(HeadlightPreset::DEFAULT.percent().get(), 100);
        assert_eq!(
            HeadlightPreset::DEFAULT.next().prev(),
            HeadlightPreset::DEFAULT
        );
    }
}
