//! One-boot EEPROM next-slot byte and loader boot-slot wire codec.
//!
//! Reserves only the final byte of the 448-byte HK32F030M data EEPROM
//! (`0x0C00_01BF`) so the lower 447 bytes (`0x0C00_0000..0x0C00_01BF`, such as
//! ALCM settings at `0x0C00_0000`) remain untouched.
//!
//! Encoding (`BOOT_PREF_LEN = 1`):
//! - `0x3C` (`0b0011_1100`): Slot A (`SlotId::A`)
//! - `0xC3` (`0b1100_0011`): Slot B (`SlotId::B`)
//! - All other 254 values (including erased `0xFF`/`0xAA`, `0x00`, and `0x55`):
//!   no pending one-boot override (default newest-slot boot).
//!
//! `0x3C` and `0xC3` are bitwise complements (Hamming distance 8 between them
//! and Hamming distance 4 from `0x00`, `0x55`, `0xAA`, and `0xFF`). Before
//! programming a new choice, `lcm-loader` erases the byte and verifies an erased
//! value (`0xFF` or `0xAA`) so a power cut between erase and program leaves no
//! valid selection.

use hk32f030m::memory::{EEPROM_END, EEPROM_START};

use super::{BootCandidates, SlotId, seal_frame};

/// Length in bytes of the one-boot EEPROM code.
pub const BOOT_PREF_LEN: usize = 1;
/// Byte offset of the one-boot code inside HK32 data EEPROM (final byte, offset 447).
pub const BOOT_PREF_OFFSET: u32 = (EEPROM_END - EEPROM_START) - 1;
/// Memory-mapped address of the one-boot code (`0x0C00_01BF`).
pub const BOOT_PREF_ADDR: u32 = EEPROM_START + BOOT_PREF_OFFSET;
/// One-boot EEPROM code selecting Slot A (`0b0011_1100`).
pub const BOOT_PREF_SLOT_A: u8 = 0x3c;
/// One-boot EEPROM code selecting Slot B (`0b1100_0011`).
pub const BOOT_PREF_SLOT_B: u8 = 0xc3;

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
    assert!(BOOT_PREF_LEN == 1);
    assert!(BOOT_PREF_ADDR == 0x0c00_01bf);
    assert!(BOOT_PREF_ADDR + 1 == EEPROM_END);
    assert!(BOOT_PREF_SLOT_A ^ BOOT_PREF_SLOT_B == 0xff);
    assert!(BOOT_PREF_SLOT_A.count_ones() == 4);
    assert!((BOOT_PREF_SLOT_A ^ 0xaa).count_ones() == 4);
    assert!((BOOT_PREF_SLOT_B ^ 0xaa).count_ones() == 4);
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
        out[2..7].copy_from_slice(&BOOT_SLOT_FRAME_PREFIX);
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
    if bytes.len() < BOOT_SLOT_FRAME_PREFIX.len() {
        return false;
    }
    let mut i = 0;
    while i < BOOT_SLOT_FRAME_PREFIX.len() {
        if bytes[i] != BOOT_SLOT_FRAME_PREFIX[i] {
            return false;
        }
        i += 1;
    }
    true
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

/// Validate a 12-byte `BOOT_SLOT_SET` frame in place at the start of `buf`,
/// compute `(status, valid_mask)` via `decide`, and seal the matching 14-byte
/// `BOOT_SLOT_ACK` frame in place at the start of `buf`.
///
/// Reuses the already-validated prefix, `slot`, and `seq` bytes in `buf[2..9]`
/// so embedded callers avoid redundant copies and stack spills while preserving
/// byte-for-byte parity with [`BootSlotAck::encode_into`].
pub fn reply_boot_slot_set_in_place(
    buf: &mut [u8; BOOT_SLOT_ACK_LEN],
    decide: impl FnOnce(BootSlotSet) -> (BootSlotStatus, u8),
) -> Option<BootSlotStatus> {
    let (frame, _) = buf.split_first_chunk::<BOOT_SLOT_SET_LEN>()?;
    let req = decode_boot_slot_set(frame)?;
    let (status, valid_mask) = decide(req);
    buf[9] = status.as_u8();
    buf[10] = valid_mask;
    seal_frame(buf);
    Some(status)
}

/// Validate framing, CRC-16, and prefix on a 12-byte `BOOT_SLOT_SET` frame.
#[must_use]
pub fn decode_boot_slot_set(frame: &[u8; BOOT_SLOT_SET_LEN]) -> Option<BootSlotSet> {
    let payload: &[u8; BOOT_SLOT_SET_PAYLOAD_LEN] =
        vesc_protocol::parse_short_frame(frame)?.try_into().ok()?;
    if !payload[..BOOT_SLOT_FRAME_PREFIX.len()]
        .iter()
        .zip(&BOOT_SLOT_FRAME_PREFIX)
        .all(|(a, b)| a == b)
    {
        return None;
    }
    Some(BootSlotSet {
        slot: payload[5],
        seq: payload[6],
    })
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

/// Encode the 1-byte high-Hamming-distance one-boot EEPROM code for `slot`.
#[must_use]
pub const fn encode_boot_pref(slot: SlotId) -> u8 {
    match slot {
        SlotId::A => BOOT_PREF_SLOT_A,
        SlotId::B => BOOT_PREF_SLOT_B,
    }
}

/// Decode a 1-byte one-boot EEPROM code.
///
/// Returns `None` for all values other than [`BOOT_PREF_SLOT_A`] (`0x3C`) and
/// [`BOOT_PREF_SLOT_B`] (`0xC3`), including erased (`0xFF`/`0xAA`), `0x00`,
/// `0x55`, and any torn/corrupt byte.
#[must_use]
pub const fn decode_boot_pref(raw: u8) -> Option<SlotId> {
    match raw {
        BOOT_PREF_SLOT_A => Some(SlotId::A),
        BOOT_PREF_SLOT_B => Some(SlotId::B),
        _ => None,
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
    fn boot_pref_roundtrips_and_rejects_all_other_254_values() {
        assert_eq!(encode_boot_pref(SlotId::A), BOOT_PREF_SLOT_A);
        assert_eq!(encode_boot_pref(SlotId::B), BOOT_PREF_SLOT_B);
        assert_eq!(decode_boot_pref(BOOT_PREF_SLOT_A), Some(SlotId::A));
        assert_eq!(decode_boot_pref(BOOT_PREF_SLOT_B), Some(SlotId::B));

        // Complementary 8-bit distance between A and B; 4-bit distance from common blank fills.
        assert_eq!((BOOT_PREF_SLOT_A ^ BOOT_PREF_SLOT_B).count_ones(), 8);
        for blank in [0x00u8, 0x55, 0xaa, 0xff] {
            assert_eq!(decode_boot_pref(blank), None);
            assert_eq!((BOOT_PREF_SLOT_A ^ blank).count_ones(), 4);
            assert_eq!((BOOT_PREF_SLOT_B ^ blank).count_ones(), 4);
        }

        // Every other byte value decodes to None.
        for raw in 0u8..=u8::MAX {
            let expected = match raw {
                BOOT_PREF_SLOT_A => Some(SlotId::A),
                BOOT_PREF_SLOT_B => Some(SlotId::B),
                _ => None,
            };
            assert_eq!(decode_boot_pref(raw), expected, "raw={raw:#04x}");
        }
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

        let mut in_place = [0u8; BOOT_SLOT_ACK_LEN];
        in_place[..BOOT_SLOT_SET_LEN].copy_from_slice(&frame);
        let status = reply_boot_slot_set_in_place(&mut in_place, |seen| {
            assert_eq!(seen, req);
            (BootSlotStatus::Ok, 0b11)
        });
        assert_eq!(status, Some(BootSlotStatus::Ok));
        assert_eq!(in_place, ack_frame);

        let mut bad_in_place = [0u8; BOOT_SLOT_ACK_LEN];
        bad_in_place[..BOOT_SLOT_SET_LEN].copy_from_slice(&bad_prefix);
        assert_eq!(
            reply_boot_slot_set_in_place(&mut bad_in_place, |_| unreachable!()),
            None
        );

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
