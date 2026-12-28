//! One-boot EEPROM next-slot record and loader boot-slot wire codec.
//!
//! Reserves only the final 8 bytes of the 448-byte HK32F030M data EEPROM
//! (`0x0C00_01B8..0x0C00_01C0`) so lower offsets (such as ALCM settings at
//! `0x0C00_0000`) remain untouched.
//!
//! Record layout (`BOOT_PREF_LEN = 8`):
//! - `[0..4]`: magic/version tag `b"BTS1"`
//! - `[4]`: target slot (`0` = Slot A, `1` = Slot B)
//! - `[5]`: reserved (`0`)
//! - `[6..8]`: big-endian CRC-16/XMODEM over bytes `[0..6]`, written last so a
//!   power loss mid-write leaves the record invalid.

use hk32f030m::memory::{EEPROM_END, EEPROM_START};

use super::{BootCandidates, SlotId, seal_frame};

/// Length in bytes of the one-boot EEPROM record.
pub const BOOT_PREF_LEN: usize = 8;
/// Length of the trailing CRC-16 written last during EEPROM updates.
pub const BOOT_PREF_CRC_LEN: usize = 2;
/// Byte offset of the one-boot record inside HK32 data EEPROM (final 8 bytes).
pub const BOOT_PREF_OFFSET: u32 = (EEPROM_END - EEPROM_START) - 8;
/// Memory-mapped address of the one-boot record (`0x0C00_01B8`).
pub const BOOT_PREF_ADDR: u32 = EEPROM_START + BOOT_PREF_OFFSET;
/// Magic + schema tag for the one-boot EEPROM record.
pub const BOOT_PREF_MAGIC: [u8; 4] = *b"BTS1";

/// Wire prefix for boot-slot control frames (`[36, 0xf5, b'P', b'V', 2]`).
/// Distinct from OTA recovery frames (`..., 1`) and `BENCH_REBOOT_FRAME` (`..., 0xfe`).
pub const BOOT_SLOT_FRAME_PREFIX: [u8; 5] = [36, 0xf5, b'P', b'V', 2];
/// Payload length of a `BOOT_SLOT_SET` short frame (`prefix[5] + slot[1] + seq[1]`).
pub const BOOT_SLOT_SET_PAYLOAD_LEN: usize = 7;
/// Total wire length of a `BOOT_SLOT_SET` short frame (`12`).
pub const BOOT_SLOT_SET_LEN: usize =
    BOOT_SLOT_SET_PAYLOAD_LEN + vesc_protocol::SHORT_FRAME_OVERHEAD;
/// Payload length of a `BOOT_SLOT_ACK` short frame
/// (`prefix[5] + slot[1] + seq[1] + status[1] + valid_mask[1]`).
pub const BOOT_SLOT_ACK_PAYLOAD_LEN: usize = 9;
/// Total wire length of a `BOOT_SLOT_ACK` short frame (`14`).
pub const BOOT_SLOT_ACK_LEN: usize =
    BOOT_SLOT_ACK_PAYLOAD_LEN + vesc_protocol::SHORT_FRAME_OVERHEAD;

const _: () = {
    assert!(BOOT_PREF_LEN == 8);
    assert!(BOOT_PREF_ADDR == 0x0c00_01b8);
    assert!(BOOT_PREF_ADDR + 8 == EEPROM_END);
    assert!(BOOT_SLOT_SET_LEN == 12);
    assert!(BOOT_SLOT_ACK_LEN == 14);
};

/// Result status returned by `lcm-loader` in a `BOOT_SLOT_ACK` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BootSlotStatus {
    /// Target slot was valid, written to EEPROM, and confirmed via readback.
    Ok = 0,
    /// Requested slot index was out of range or has no valid application image.
    InvalidSlot = 1,
    /// Loader refused the EEPROM write (for example `FLASH_WRPR` mismatch).
    WriteProtected = 2,
    /// EEPROM erase, program, timeout, or readback verification failed.
    WriteFailed = 3,
}

impl BootSlotStatus {
    /// Decode a wire status byte.
    #[must_use]
    pub const fn try_from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Ok),
            1 => Some(Self::InvalidSlot),
            2 => Some(Self::WriteProtected),
            3 => Some(Self::WriteFailed),
            _ => None,
        }
    }

    /// Return the wire status byte.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::InvalidSlot => 1,
            Self::WriteProtected => 2,
            Self::WriteFailed => 3,
        }
    }
}

/// Decoded `BOOT_SLOT_SET` request frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BootSlotSet {
    /// Raw requested slot byte (`0` = A, `1` = B; kept raw so loader replies `InvalidSlot`).
    pub slot: u8,
    /// Host/bridge sequence byte echoed in `BOOT_SLOT_ACK` to reject stale replies.
    pub seq: u8,
}

impl BootSlotSet {
    /// Encode and seal a 12-byte `BOOT_SLOT_SET` short frame into `out`.
    pub fn encode_into(self, out: &mut [u8; BOOT_SLOT_SET_LEN]) {
        let [p0, p1, p2, p3, p4] = BOOT_SLOT_FRAME_PREFIX;
        out[2] = p0;
        out[3] = p1;
        out[4] = p2;
        out[5] = p3;
        out[6] = p4;
        out[7] = self.slot;
        out[8] = self.seq;
        seal_frame(out);
    }

    /// Build a sealed 12-byte `BOOT_SLOT_SET` short frame.
    #[must_use]
    pub fn encode(self) -> [u8; BOOT_SLOT_SET_LEN] {
        let mut out = [0u8; BOOT_SLOT_SET_LEN];
        self.encode_into(&mut out);
        out
    }

    /// Return the validated [`SlotId`] if `self.slot` is `0` or `1`.
    #[must_use]
    pub const fn slot_id(self) -> Option<SlotId> {
        SlotId::try_from_u8(self.slot)
    }
}

/// Decoded `BOOT_SLOT_ACK` reply frame emitted by `lcm-loader`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BootSlotAck {
    /// Echoed requested slot byte.
    pub slot: u8,
    /// Echoed request sequence byte.
    pub seq: u8,
    /// Outcome of validating, writing, and reading back the EEPROM record.
    pub status: BootSlotStatus,
    /// Bitmask of valid installed application slots (`bit 0` = Slot A, `bit 1` = Slot B).
    pub valid_mask: u8,
}

impl BootSlotAck {
    /// Encode and seal a 14-byte `BOOT_SLOT_ACK` short frame into `out`.
    pub fn encode_into(self, out: &mut [u8; BOOT_SLOT_ACK_LEN]) {
        let [p0, p1, p2, p3, p4] = BOOT_SLOT_FRAME_PREFIX;
        out[2] = p0;
        out[3] = p1;
        out[4] = p2;
        out[5] = p3;
        out[6] = p4;
        out[7] = self.slot;
        out[8] = self.seq;
        out[9] = self.status.as_u8();
        out[10] = self.valid_mask;
        seal_frame(out);
    }

    /// Build a sealed 14-byte `BOOT_SLOT_ACK` short frame.
    #[must_use]
    pub fn encode(self) -> [u8; BOOT_SLOT_ACK_LEN] {
        let mut out = [0u8; BOOT_SLOT_ACK_LEN];
        self.encode_into(&mut out);
        out
    }
}

const fn has_boot_slot_prefix(bytes: &[u8]) -> bool {
    bytes.len() >= BOOT_SLOT_FRAME_PREFIX.len()
        && bytes[0] == BOOT_SLOT_FRAME_PREFIX[0]
        && bytes[1] == BOOT_SLOT_FRAME_PREFIX[1]
        && bytes[2] == BOOT_SLOT_FRAME_PREFIX[2]
        && bytes[3] == BOOT_SLOT_FRAME_PREFIX[3]
        && bytes[4] == BOOT_SLOT_FRAME_PREFIX[4]
}

/// Decode a `BOOT_SLOT_SET` request from an already CRC-validated 7-byte payload.
#[must_use]
pub const fn decode_boot_slot_set_payload(
    payload: &[u8; BOOT_SLOT_SET_PAYLOAD_LEN],
) -> Option<BootSlotSet> {
    if !has_boot_slot_prefix(payload) {
        return None;
    }
    Some(BootSlotSet {
        slot: payload[5],
        seq: payload[6],
    })
}

/// Validate framing, CRC-16, and prefix on a 12-byte `BOOT_SLOT_SET` frame.
#[must_use]
pub fn decode_boot_slot_set(frame: &[u8; BOOT_SLOT_SET_LEN]) -> Option<BootSlotSet> {
    let payload: &[u8; BOOT_SLOT_SET_PAYLOAD_LEN] =
        vesc_protocol::parse_short_frame(frame)?.try_into().ok()?;
    decode_boot_slot_set_payload(payload)
}

/// Decode a `BOOT_SLOT_ACK` reply from an already CRC-validated 9-byte payload.
#[must_use]
pub const fn decode_boot_slot_ack_payload(
    payload: &[u8; BOOT_SLOT_ACK_PAYLOAD_LEN],
) -> Option<BootSlotAck> {
    if !has_boot_slot_prefix(payload) {
        return None;
    }
    let Some(status) = BootSlotStatus::try_from_u8(payload[7]) else {
        return None;
    };
    Some(BootSlotAck {
        slot: payload[5],
        seq: payload[6],
        status,
        valid_mask: payload[8],
    })
}

/// Validate framing, CRC-16, prefix, and status byte on a 14-byte `BOOT_SLOT_ACK` frame.
#[must_use]
pub fn decode_boot_slot_ack(frame: &[u8; BOOT_SLOT_ACK_LEN]) -> Option<BootSlotAck> {
    let payload: &[u8; BOOT_SLOT_ACK_PAYLOAD_LEN] =
        vesc_protocol::parse_short_frame(frame)?.try_into().ok()?;
    decode_boot_slot_ack_payload(payload)
}

/// Encode an 8-byte CRC-16-protected one-boot EEPROM record for `slot`.
#[must_use]
pub const fn encode_boot_pref(slot: SlotId) -> [u8; BOOT_PREF_LEN] {
    let body = [
        BOOT_PREF_MAGIC[0],
        BOOT_PREF_MAGIC[1],
        BOOT_PREF_MAGIC[2],
        BOOT_PREF_MAGIC[3],
        slot.as_u8(),
        0,
    ];
    let crc = crate::crc(&body).to_be_bytes();
    [
        body[0], body[1], body[2], body[3], body[4], body[5], crc[0], crc[1],
    ]
}

/// Decode and validate an 8-byte one-boot EEPROM record.
///
/// Returns `None` for erased (`0xFF`/`0x00`/`0xAA`), torn, corrupt, wrong-magic,
/// nonzero-reserved, or invalid-slot records.
#[must_use]
pub const fn decode_boot_pref(bytes: &[u8; BOOT_PREF_LEN]) -> Option<SlotId> {
    if bytes[0] != BOOT_PREF_MAGIC[0]
        || bytes[1] != BOOT_PREF_MAGIC[1]
        || bytes[2] != BOOT_PREF_MAGIC[2]
        || bytes[3] != BOOT_PREF_MAGIC[3]
        || bytes[5] != 0
    {
        return None;
    }
    let Some(slot) = SlotId::try_from_u8(bytes[4]) else {
        return None;
    };
    let body = [bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]];
    let stored = u16::from_be_bytes([bytes[6], bytes[7]]);
    if crate::crc(&body) == stored {
        Some(slot)
    } else {
        None
    }
}

/// Compute the 2-bit validity mask (`bit 0` = Slot A, `bit 1` = Slot B) from [`BootCandidates`].
#[must_use]
pub const fn valid_slot_mask(candidates: BootCandidates) -> u8 {
    match candidates {
        BootCandidates::Empty => 0,
        BootCandidates::One(only) => 1u8 << only.id().as_u8(),
        BootCandidates::Two { .. } => 0b11,
    }
}

/// Return `true` if `slot` holds a verified application image in `candidates`.
#[must_use]
pub const fn slot_is_valid(candidates: BootCandidates, slot: SlotId) -> bool {
    (valid_slot_mask(candidates) & (1u8 << slot.as_u8())) != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::{ImageVersion, VerifiedSlot};

    #[test]
    fn boot_pref_roundtrips_and_rejects_corrupt_torn_and_invalid_records() {
        for slot in [SlotId::A, SlotId::B] {
            let encoded = encode_boot_pref(slot);
            assert_eq!(decode_boot_pref(&encoded), Some(slot));

            // Single-bit flip in every byte fails validation.
            for idx in 0..BOOT_PREF_LEN {
                let mut flipped = encoded;
                flipped[idx] ^= 1;
                assert_eq!(decode_boot_pref(&flipped), None, "bit flip at {idx}");
            }
        }

        // Erased / blank patterns always decode as None.
        for fill in [0x00, 0xaa, 0xff] {
            assert_eq!(decode_boot_pref(&[fill; BOOT_PREF_LEN]), None);
        }

        // Torn transition from A to B before CRC update fails validation.
        let mut torn = encode_boot_pref(SlotId::A);
        torn[4] = SlotId::B.as_u8();
        assert_eq!(decode_boot_pref(&torn), None);

        // Invalid slot with valid CRC still rejected.
        let mut bad_slot = [b'B', b'T', b'S', b'1', 2, 0, 0, 0];
        let crc = crate::crc(&bad_slot[..6]).to_be_bytes();
        bad_slot[6] = crc[0];
        bad_slot[7] = crc[1];
        assert_eq!(decode_boot_pref(&bad_slot), None);

        // Non-zero reserved byte with valid CRC still rejected.
        let mut bad_rsv = [b'B', b'T', b'S', b'1', 0, 1, 0, 0];
        let crc = crate::crc(&bad_rsv[..6]).to_be_bytes();
        bad_rsv[6] = crc[0];
        bad_rsv[7] = crc[1];
        assert_eq!(decode_boot_pref(&bad_rsv), None);
    }

    #[test]
    fn boot_slot_set_and_ack_frames_roundtrip_and_reject_bad_crc_or_prefix() {
        let req = BootSlotSet {
            slot: SlotId::B.as_u8(),
            seq: 7,
        };
        let frame = req.encode();
        assert_eq!(decode_boot_slot_set(&frame), Some(req));

        let mut bad_crc = frame;
        bad_crc[9] ^= 0xff;
        assert_eq!(decode_boot_slot_set(&bad_crc), None);

        let mut bad_prefix = frame;
        bad_prefix[6] = 1; // OTA frame prefix
        assert!(vesc_protocol::seal_short_frame(&mut bad_prefix));
        assert_eq!(decode_boot_slot_set(&bad_prefix), None);

        // Raw invalid slot byte is preserved so loader can return InvalidSlot.
        let invalid = BootSlotSet { slot: 2, seq: 9 };
        let decoded = decode_boot_slot_set(&invalid.encode()).unwrap();
        assert_eq!(decoded.slot, 2);
        assert_eq!(decoded.slot_id(), None);

        let ack = BootSlotAck {
            slot: 1,
            seq: 7,
            status: BootSlotStatus::Ok,
            valid_mask: 0b11,
        };
        let ack_frame = ack.encode();
        assert_eq!(decode_boot_slot_ack(&ack_frame), Some(ack));

        let mut bad_status = ack_frame;
        bad_status[9] = 4;
        assert!(vesc_protocol::seal_short_frame(&mut bad_status));
        assert_eq!(decode_boot_slot_ack(&bad_status), None);
    }

    #[test]
    fn valid_slot_mask_matches_candidates() {
        let _ = VerifiedSlot::id;
        let _ = ImageVersion::try_new(1).unwrap();
        assert_eq!(valid_slot_mask(BootCandidates::Empty), 0);
        assert!(!slot_is_valid(BootCandidates::Empty, SlotId::A));
        assert!(!slot_is_valid(BootCandidates::Empty, SlotId::B));
    }
}
