//! Strict decoder for bounded lighting relay payload commands.

use vesc_protocol::{BeReader, wire_enum};

use crate::{Percent, anim::Effect, prefs::AnimSlot};

wire_enum! {
    /// Wire opcodes for lighting and guarded service relay commands.
    enum RelayOpcode {
        SetHeadlightBrightness = 0x01,
        SetStatusBrightness = 0x02,
        ToggleHeadlights = 0x03,
        CyclePreset = 0x04,
        SetMute = 0x05,
        ToggleMute = 0x06,
        SetAnimation = 0x07,
        SetPersonalColor = 0x08,
        RemoteShutdown = 0x09,
        EnterOta = 0x0a,
        FactoryReset = 0x0b,
    }
}

/// A validated lighting or guarded service command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayCommand {
    /// Set headlight level (0 through 100 percent).
    SetHeadlightBrightness(Percent),
    /// Set status LED level (0 through 100 percent).
    SetStatusBrightness(Percent),
    /// Toggle the headlight enable flag.
    ToggleHeadlights,
    /// Advance the headlight preset.
    CyclePreset,
    /// Set mute state.
    SetMute(bool),
    /// Toggle mute state.
    ToggleMute,
    /// Set an animation for a persistent context slot.
    SetAnimation {
        /// Slot number, from 0 through 4.
        slot: AnimSlot,
        /// Animation identifier, from 0 through 13.
        effect: Effect,
    },
    /// Set personal color hue.
    SetPersonalColor(u8),
    /// Request shutdown; caller must enforce a parked guard.
    RemoteShutdown,
    /// Request OTA mode; caller must enforce a parked guard.
    EnterOta,
    /// Request factory reset.
    FactoryReset,
}

/// Decode one complete relay command. Malformed, out-of-range, and unknown
/// opcodes are rejected. The payload format is `[opcode, arguments...]`.
/// No opcode controls the charge MOSFET.
#[must_use]
pub fn decode_relay_payload(payload: &[u8]) -> Option<RelayCommand> {
    let mut reader = BeReader::new(payload);
    let opcode = RelayOpcode::from_wire_id(reader.read_u8().ok()?)?;
    let cmd = match opcode {
        RelayOpcode::SetHeadlightBrightness => {
            RelayCommand::SetHeadlightBrightness(Percent::try_new(reader.read_u8().ok()?)?)
        }
        RelayOpcode::SetStatusBrightness => {
            RelayCommand::SetStatusBrightness(Percent::try_new(reader.read_u8().ok()?)?)
        }
        RelayOpcode::ToggleHeadlights => RelayCommand::ToggleHeadlights,
        RelayOpcode::CyclePreset => RelayCommand::CyclePreset,
        RelayOpcode::SetMute => RelayCommand::SetMute(reader.read_bool().ok()?),
        RelayOpcode::ToggleMute => RelayCommand::ToggleMute,
        RelayOpcode::SetAnimation => RelayCommand::SetAnimation {
            slot: AnimSlot::from_wire_id(reader.read_u8().ok()?)?,
            effect: Effect::from_wire_id(reader.read_u8().ok()?)?,
        },
        RelayOpcode::SetPersonalColor => RelayCommand::SetPersonalColor(reader.read_u8().ok()?),
        RelayOpcode::RemoteShutdown => RelayCommand::RemoteShutdown,
        RelayOpcode::EnterOta => RelayCommand::EnterOta,
        RelayOpcode::FactoryReset => RelayCommand::FactoryReset,
    };
    reader.is_empty().then_some(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_each_supported_shape() {
        assert_eq!(
            decode_relay_payload(&[1, 100]),
            Some(RelayCommand::SetHeadlightBrightness(Percent::MAX))
        );
        assert_eq!(
            decode_relay_payload(&[2, 20]),
            Some(RelayCommand::SetStatusBrightness(
                Percent::try_new(20).unwrap()
            ))
        );
        assert_eq!(
            decode_relay_payload(&[3]),
            Some(RelayCommand::ToggleHeadlights)
        );
        assert_eq!(decode_relay_payload(&[4]), Some(RelayCommand::CyclePreset));
        assert_eq!(
            decode_relay_payload(&[5, 1]),
            Some(RelayCommand::SetMute(true))
        );
        assert_eq!(decode_relay_payload(&[6]), Some(RelayCommand::ToggleMute));
        assert_eq!(
            decode_relay_payload(&[7, 4, 13]),
            Some(RelayCommand::SetAnimation {
                slot: AnimSlot::Shutdown,
                effect: Effect::Classic
            })
        );
        assert_eq!(
            decode_relay_payload(&[8, 255]),
            Some(RelayCommand::SetPersonalColor(255))
        );
        assert_eq!(
            decode_relay_payload(&[9]),
            Some(RelayCommand::RemoteShutdown)
        );
        assert_eq!(decode_relay_payload(&[10]), Some(RelayCommand::EnterOta));
        assert_eq!(
            decode_relay_payload(&[11]),
            Some(RelayCommand::FactoryReset)
        );
    }

    #[test]
    fn rejects_unknown_unsafe_malformed_and_out_of_range() {
        for p in [
            &[][..],
            &[0xff],
            &[1],
            &[1, 101],
            &[1, 1, 2],
            &[5, 2],
            &[7, 5, 0],
            &[7, 0, 14],
            &[9, 0],
            &[12],
        ] {
            assert_eq!(decode_relay_payload(p), None);
        }
    }
}
