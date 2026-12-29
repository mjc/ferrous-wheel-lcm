//! Strict decoder for bounded lighting relay payload commands.
use crate::{Percent, anim::Effect, prefs::AnimSlot};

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
///
/// Opcode assignments: `0x01` headlight level, `0x02` status level,
/// `0x03` toggle headlights, `0x04` cycle preset, `0x05` set mute,
/// `0x06` toggle mute, `0x07` animation slot and id, `0x08` personal hue,
/// `0x09` shutdown, `0x0a` OTA, and `0x0b` factory reset. No opcode controls
/// the charge MOSFET.
#[must_use]
pub fn decode_relay_payload(payload: &[u8]) -> Option<RelayCommand> {
    let (&opcode, args) = payload.split_first()?;
    match opcode {
        0x01 if args.len() == 1 && args[0] <= 100 => Some(RelayCommand::SetHeadlightBrightness(
            Percent::try_new(args[0])?,
        )),
        0x02 if args.len() == 1 && args[0] <= 100 => Some(RelayCommand::SetStatusBrightness(
            Percent::try_new(args[0])?,
        )),
        0x03 if args.is_empty() => Some(RelayCommand::ToggleHeadlights),
        0x04 if args.is_empty() => Some(RelayCommand::CyclePreset),
        0x05 if args.len() == 1 && args[0] <= 1 => Some(RelayCommand::SetMute(args[0] != 0)),
        0x06 if args.is_empty() => Some(RelayCommand::ToggleMute),
        0x07 if args.len() == 2 => Some(RelayCommand::SetAnimation {
            slot: AnimSlot::from_u8(args[0])?,
            effect: Effect::from_u8(args[1])?,
        }),
        0x08 if args.len() == 1 => Some(RelayCommand::SetPersonalColor(args[0])),
        0x09 if args.is_empty() => Some(RelayCommand::RemoteShutdown),
        0x0a if args.is_empty() => Some(RelayCommand::EnterOta),
        0x0b if args.is_empty() => Some(RelayCommand::FactoryReset),
        _ => None,
    }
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
