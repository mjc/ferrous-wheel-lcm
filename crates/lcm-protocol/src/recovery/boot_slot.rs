//! Diagnostic `bench-ota` app-side A/B slot-switch wire codec.
//!
//! Works with the existing unmodified dual-slot loader (no EEPROM writes and no
//! loader upgrade required):
//! - Normal reset (`SYSRESETREQ`) boots the newest verified slot (and arms IWDG
//!   when both slots are valid).
//! - Watchdog reset (`IWDGRSTF`) boots the older verified slot (without IWDG).
//!
//! The bridge sends [`BOOT_SLOT_SWITCH_A_FRAME`] or [`BOOT_SLOT_SWITCH_B_FRAME`]
//! immediately after a fresh app poll. Only `bench-ota` apps handle the frame:
//! they verify both flash slots and RFC 1982 version ordering (including
//! wraparound), reply with [`BootSlotAck`], and then either stay put (same slot
//! or invalid target), issue `SYSRESETREQ` (target is newest), or perform a
//! bounded wait without petting IWDG (target is older) so an already-armed
//! watchdog resets into the older slot without hanging permanently if unarmed.

use super::{SlotId, seal_frame};

/// Wire prefix for app-side boot-slot ACK frames (`[36, 0xf5, b'P', b'V', 2]`).
/// Distinct from OTA (`1`), running-app identity (`3`), switch requests (`4`/`5`),
/// and `BENCH_REBOOT_FRAME` (`0xfe`).
pub const BOOT_SLOT_FRAME_PREFIX: [u8; 5] = [36, 0xf5, b'P', b'V', 2];
/// Control tag inside the 10-byte switch-to-Slot-A short frame.
pub const BOOT_SLOT_SWITCH_A_TAG: u8 = 4;
/// Control tag inside the 10-byte switch-to-Slot-B short frame.
pub const BOOT_SLOT_SWITCH_B_TAG: u8 = 5;
/// Payload length of a `BOOT_SLOT_SWITCH` short frame (`5`).
pub const BOOT_SLOT_SWITCH_PAYLOAD_LEN: usize = 5;
/// Total wire length of a `BOOT_SLOT_SWITCH` short frame (`10`).
pub const BOOT_SLOT_SWITCH_LEN: usize =
    BOOT_SLOT_SWITCH_PAYLOAD_LEN + vesc_protocol::SHORT_FRAME_OVERHEAD;
/// Payload length of a `BOOT_SLOT_ACK` short frame (`prefix[5] + slot[1] + status[1] + valid_mask[1]`).
pub const BOOT_SLOT_ACK_PAYLOAD_LEN: usize = 8;
/// Total wire length of a `BOOT_SLOT_ACK` short frame (`13`).
pub const BOOT_SLOT_ACK_LEN: usize =
    BOOT_SLOT_ACK_PAYLOAD_LEN + vesc_protocol::SHORT_FRAME_OVERHEAD;

const fn seal_switch_frame(tag: u8) -> [u8; BOOT_SLOT_SWITCH_LEN] {
    let mut frame = [
        0,
        0,
        BOOT_SLOT_FRAME_PREFIX[0],
        BOOT_SLOT_FRAME_PREFIX[1],
        BOOT_SLOT_FRAME_PREFIX[2],
        BOOT_SLOT_FRAME_PREFIX[3],
        tag,
        0,
        0,
        0,
    ];
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
}

/// Pre-sealed 10-byte UART frame requesting a diagnostic `bench-ota` switch to Slot A (`0`).
pub const BOOT_SLOT_SWITCH_A_FRAME: [u8; BOOT_SLOT_SWITCH_LEN] =
    seal_switch_frame(BOOT_SLOT_SWITCH_A_TAG);
/// Pre-sealed 10-byte UART frame requesting a diagnostic `bench-ota` switch to Slot B (`1`).
pub const BOOT_SLOT_SWITCH_B_FRAME: [u8; BOOT_SLOT_SWITCH_LEN] =
    seal_switch_frame(BOOT_SLOT_SWITCH_B_TAG);

const BOOT_SLOT_SWITCH_FRAMES: [[u8; BOOT_SLOT_SWITCH_LEN]; 2] =
    [BOOT_SLOT_SWITCH_A_FRAME, BOOT_SLOT_SWITCH_B_FRAME];

const _: () = {
    assert!(BOOT_SLOT_SWITCH_LEN == 10);
    assert!(BOOT_SLOT_ACK_PAYLOAD_LEN == 8);
    assert!(BOOT_SLOT_ACK_LEN == 13);
};

/// Return the pre-sealed 10-byte `BOOT_SLOT_SWITCH` wire frame for `slot`.
#[must_use]
pub const fn boot_slot_switch_frame(slot: SlotId) -> &'static [u8; BOOT_SLOT_SWITCH_LEN] {
    &BOOT_SLOT_SWITCH_FRAMES[slot.index()]
}

/// Match an exact pre-sealed 10-byte `BOOT_SLOT_SWITCH` wire frame (including CRC-16).
#[must_use]
pub fn decode_boot_slot_switch_slice(bytes: &[u8]) -> Option<SlotId> {
    if bytes.len() != BOOT_SLOT_SWITCH_LEN {
        return None;
    }
    [SlotId::A, SlotId::B].into_iter().find(|&slot| {
        bytes
            .iter()
            .zip(boot_slot_switch_frame(slot))
            .all(|(&a, &b)| a == b)
    })
}

/// Result status returned by a `bench-ota` app in a `BOOT_SLOT_ACK` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BootSlotStatus {
    /// Switch accepted; app will reboot to the target slot (`SYSRESETREQ` if
    /// newest, bounded IWDG expiry if older). Callers must still wait for a
    /// fresh post-reboot `AppIdentity` matching the requested slot.
    Switching = 0,
    /// Requested slot is already running and verified; no reboot performed.
    AlreadyRunning = 1,
    /// Requested slot (or the dual-slot pair) is missing or failed verification.
    InvalidSlot = 2,
}

impl BootSlotStatus {
    /// Decode a wire status byte.
    #[must_use]
    pub const fn try_from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Switching),
            1 => Some(Self::AlreadyRunning),
            2 => Some(Self::InvalidSlot),
            _ => None,
        }
    }

    /// Return the wire status byte.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Switching => 0,
            Self::AlreadyRunning => 1,
            Self::InvalidSlot => 2,
        }
    }
}

/// Decoded `BOOT_SLOT_ACK` reply frame emitted by a `bench-ota` application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BootSlotAck {
    /// Requested target slot (`A` or `B`).
    pub slot: SlotId,
    /// Outcome of validating both flash slots and initiating any reset.
    pub status: BootSlotStatus,
    /// Bitmask of valid installed application slots (`bit 0` = Slot A, `bit 1` = Slot B).
    pub valid_mask: u8,
}

impl BootSlotAck {
    /// Encode and seal a 13-byte `BOOT_SLOT_ACK` short frame into `out`.
    pub fn encode_into(self, out: &mut [u8; BOOT_SLOT_ACK_LEN]) {
        let [p0, p1, p2, p3, p4] = BOOT_SLOT_FRAME_PREFIX;
        out[2] = p0;
        out[3] = p1;
        out[4] = p2;
        out[5] = p3;
        out[6] = p4;
        out[7] = self.slot.as_u8();
        out[8] = self.status.as_u8();
        out[9] = self.valid_mask;
        seal_frame(out);
    }

    /// Build a sealed 13-byte `BOOT_SLOT_ACK` short frame.
    #[must_use]
    pub fn encode(self) -> [u8; BOOT_SLOT_ACK_LEN] {
        let mut out = [0u8; BOOT_SLOT_ACK_LEN];
        self.encode_into(&mut out);
        out
    }
}

/// Decode a `BOOT_SLOT_ACK` reply from an already CRC-validated 8-byte payload.
#[must_use]
pub const fn decode_boot_slot_ack_payload(
    payload: &[u8; BOOT_SLOT_ACK_PAYLOAD_LEN],
) -> Option<BootSlotAck> {
    if payload[0] != BOOT_SLOT_FRAME_PREFIX[0]
        || payload[1] != BOOT_SLOT_FRAME_PREFIX[1]
        || payload[2] != BOOT_SLOT_FRAME_PREFIX[2]
        || payload[3] != BOOT_SLOT_FRAME_PREFIX[3]
        || payload[4] != BOOT_SLOT_FRAME_PREFIX[4]
    {
        return None;
    }
    let Some(slot) = SlotId::try_from_u8(payload[5]) else {
        return None;
    };
    let Some(status) = BootSlotStatus::try_from_u8(payload[6]) else {
        return None;
    };
    Some(BootSlotAck {
        slot,
        status,
        valid_mask: payload[7],
    })
}

/// Validate framing, CRC-16, prefix, slot, and status byte on a 13-byte `BOOT_SLOT_ACK` frame.
#[must_use]
pub fn decode_boot_slot_ack(frame: &[u8; BOOT_SLOT_ACK_LEN]) -> Option<BootSlotAck> {
    let payload: &[u8; BOOT_SLOT_ACK_PAYLOAD_LEN] =
        vesc_protocol::parse_short_frame(frame)?.try_into().ok()?;
    decode_boot_slot_ack_payload(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_frames_roundtrip_and_reject_corrupt_or_other_tags() {
        for (slot, tag) in [
            (SlotId::A, BOOT_SLOT_SWITCH_A_TAG),
            (SlotId::B, BOOT_SLOT_SWITCH_B_TAG),
        ] {
            let frame = *boot_slot_switch_frame(slot);
            assert_eq!(decode_boot_slot_switch_slice(&frame), Some(slot));
            let payload = vesc_protocol::parse_short_frame(&frame).expect("valid short frame");
            assert_eq!(&payload[..4], &BOOT_SLOT_FRAME_PREFIX[..4]);
            assert_eq!(payload[4], tag);

            // Any single-bit flip is rejected.
            for idx in 0..frame.len() {
                let mut flipped = frame;
                flipped[idx] ^= 1;
                assert_eq!(decode_boot_slot_switch_slice(&flipped), None);
            }
        }

        // Valid CRC with another tag is rejected.
        let mut bad_tag = BOOT_SLOT_SWITCH_A_FRAME;
        bad_tag[6] = 6;
        assert!(vesc_protocol::seal_short_frame(&mut bad_tag));
        assert_eq!(decode_boot_slot_switch_slice(&bad_tag), None);

        // Distinct from BENCH_REBOOT_FRAME and APP_ID_QUERY_FRAME.
        assert_eq!(
            decode_boot_slot_switch_slice(&crate::recovery::BENCH_REBOOT_FRAME),
            None
        );
        assert_eq!(
            decode_boot_slot_switch_slice(&crate::recovery::APP_ID_QUERY_FRAME),
            None
        );
    }

    #[test]
    fn boot_slot_ack_roundtrips_and_rejects_bad_crc_prefix_slot_or_status() {
        for (slot, status, mask) in [
            (SlotId::A, BootSlotStatus::Switching, 0b11),
            (SlotId::B, BootSlotStatus::AlreadyRunning, 0b10),
            (SlotId::B, BootSlotStatus::InvalidSlot, 0b01),
        ] {
            let ack = BootSlotAck {
                slot,
                status,
                valid_mask: mask,
            };
            let frame = ack.encode();
            assert_eq!(decode_boot_slot_ack(&frame), Some(ack));
        }

        let base = BootSlotAck {
            slot: SlotId::A,
            status: BootSlotStatus::Switching,
            valid_mask: 0b11,
        }
        .encode();

        let mut bad_crc = base;
        bad_crc[10] ^= 0xff;
        assert_eq!(decode_boot_slot_ack(&bad_crc), None);

        let mut bad_prefix = base;
        bad_prefix[6] = 1;
        assert!(vesc_protocol::seal_short_frame(&mut bad_prefix));
        assert_eq!(decode_boot_slot_ack(&bad_prefix), None);

        let mut bad_slot = base;
        bad_slot[7] = 2;
        assert!(vesc_protocol::seal_short_frame(&mut bad_slot));
        assert_eq!(decode_boot_slot_ack(&bad_slot), None);

        let mut bad_status = base;
        bad_status[8] = 3;
        assert!(vesc_protocol::seal_short_frame(&mut bad_status));
        assert_eq!(decode_boot_slot_ack(&bad_status), None);
    }
}
