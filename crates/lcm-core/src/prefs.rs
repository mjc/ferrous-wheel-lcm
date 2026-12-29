//! Compact persistent lighting preferences encoded with `vesc-protocol` cursors.

use vesc_protocol::{BeReader, BeWriter, buffer::flag_if, crc16, wire_enum};

use crate::Percent;
use crate::anim::Effect;

/// Serialized preference record size (including trailing CRC-16/XMODEM).
pub const PREFS_BYTES: usize = 16;
const MAGIC: [u8; 2] = *b"LP";
const VERSION: u8 = 1;
const FLAG_BEEP: u8 = 1 << 0;
const FLAG_HEADLIGHTS: u8 = 1 << 1;
const FLAG_STATUS_LEDS: u8 = 1 << 2;
const FLAG_DUTY_ALERTS: u8 = 1 << 3;
const FLAG_IDLE_TIMEOUT: u8 = 1 << 4;
const RESERVED_FLAGS_MASK: u8 =
    !(FLAG_BEEP | FLAG_HEADLIGHTS | FLAG_STATUS_LEDS | FLAG_DUTY_ALERTS | FLAG_IDLE_TIMEOUT);

/// Validated headlight preset index (`0..=3`).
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

/// Validated high-duty alert threshold (`70..=95` percent).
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

impl AnimSlot {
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
        let flags = flag_if(self.enable_beep, FLAG_BEEP)
            | flag_if(self.enable_headlights, FLAG_HEADLIGHTS)
            | flag_if(self.enable_status_leds, FLAG_STATUS_LEDS)
            | flag_if(self.enable_duty_alerts, FLAG_DUTY_ALERTS)
            | flag_if(self.idle_timeout_enabled, FLAG_IDLE_TIMEOUT);
        let (body, crc_tail) = out.split_at_mut(PREFS_BYTES - 2);
        let mut writer = BeWriter::new(body);
        let _ = writer.write_bytes(&MAGIC);
        let _ = writer.write_u8(VERSION);
        let _ = writer.write_u8(flags);
        let _ = writer.write_u8(self.headlight_preset.as_u8());
        let _ = writer.write_u8(self.headlight_brightness.get());
        let _ = writer.write_u8(self.status_brightness.get());
        let _ = writer.write_u8(self.personal_color_hue);
        let _ = writer.write_u8(self.duty_alert_pct.get());
        for effect in self.animations {
            let _ = writer.write_u8(effect.id());
        }
        let mut crc_writer = BeWriter::new(crc_tail);
        let _ = crc_writer.write_u16(crc16(body));
    }

    /// Decode a record, rejecting unknown versions, invalid animation values, or bad CRC.
    #[must_use]
    pub fn decode(raw: &[u8; PREFS_BYTES]) -> Option<Self> {
        let (body, crc_tail) = raw.split_at(PREFS_BYTES - 2);
        let mut crc_reader = BeReader::new(crc_tail);
        if crc_reader.read_u16().ok()? != crc16(body) {
            return None;
        }
        let mut reader = BeReader::new(body);
        if reader.read_array::<2>().ok()? != MAGIC || reader.read_u8().ok()? != VERSION {
            return None;
        }
        let flags = reader.read_u8().ok()?;
        if flags & RESERVED_FLAGS_MASK != 0 {
            return None;
        }
        let headlight_preset = HeadlightPreset::try_new(reader.read_u8().ok()?)?;
        let headlight_brightness = Percent::try_new(reader.read_u8().ok()?)?;
        let status_brightness = Percent::try_new(reader.read_u8().ok()?)?;
        let personal_color_hue = reader.read_u8().ok()?;
        let duty_alert_pct = DutyAlertThreshold::try_new(reader.read_u8().ok()?)?;
        let mut animations = [Effect::Off; 5];
        for slot in &mut animations {
            *slot = Effect::from_wire_id(reader.read_u8().ok()?)?;
        }
        Some(Self {
            enable_beep: flags & FLAG_BEEP != 0,
            enable_headlights: flags & FLAG_HEADLIGHTS != 0,
            enable_status_leds: flags & FLAG_STATUS_LEDS != 0,
            enable_duty_alerts: flags & FLAG_DUTY_ALERTS != 0,
            idle_timeout_enabled: flags & FLAG_IDLE_TIMEOUT != 0,
            headlight_preset,
            headlight_brightness,
            status_brightness,
            personal_color_hue,
            duty_alert_pct,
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
        let sum = crc16(&b[..14]).to_be_bytes();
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
            let sum = crc16(&b[..14]).to_be_bytes();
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
