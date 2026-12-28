//! Read-only running-application identity query and reply frames.
//!
//! Lets the bridge and VESC Tool ask the currently running `lcm-a` / `lcm-b`
//! application for its actual verified flash-manifest version and slot (`A`/`B`)
//! without updating `lcm-loader`, writing flash/EEPROM, or rebooting.
//!
//! Legacy and stock firmware silently ignore `APP_ID_QUERY_FRAME`.

use super::{
    ImageVersion, SLOT_SIZE, SlotId,
    manifest::{SlotView, verify_slot_view},
    seal_frame,
};

/// Wire prefix for running-app identity frames (`[36, 0xf5, b'P', b'V', 3]`).
/// Distinct from OTA (`1`), boot-slot control (`2`), and `BENCH_REBOOT_FRAME` (`0xfe`).
pub const APP_ID_FRAME_PREFIX: [u8; 5] = [36, 0xf5, b'P', b'V', 3];
/// Total wire length of the read-only identity query frame (`10`).
pub const APP_ID_QUERY_LEN: usize = APP_ID_FRAME_PREFIX.len() + vesc_protocol::SHORT_FRAME_OVERHEAD;
/// Payload length of the identity reply (`prefix[5] + slot[1] + version_le[4]`).
pub const APP_ID_REPLY_PAYLOAD_LEN: usize = APP_ID_FRAME_PREFIX.len() + 1 + 4;
/// Total wire length of the identity reply frame (`15`).
pub const APP_ID_REPLY_LEN: usize = APP_ID_REPLY_PAYLOAD_LEN + vesc_protocol::SHORT_FRAME_OVERHEAD;

/// Pre-sealed 10-byte read-only identity query frame sent over UART to the LCM app.
pub const APP_ID_QUERY_FRAME: [u8; APP_ID_QUERY_LEN] = {
    let mut frame = [
        0,
        0,
        APP_ID_FRAME_PREFIX[0],
        APP_ID_FRAME_PREFIX[1],
        APP_ID_FRAME_PREFIX[2],
        APP_ID_FRAME_PREFIX[3],
        APP_ID_FRAME_PREFIX[4],
        0,
        0,
        0,
    ];
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
};

const _: () = {
    assert!(APP_ID_QUERY_LEN == 10);
    assert!(APP_ID_REPLY_PAYLOAD_LEN == 10);
    assert!(APP_ID_REPLY_LEN == 15);
};

/// Verified identity of the currently executing LCM application image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AppIdentity {
    /// Physical flash slot executing the application (`A` or `B`).
    pub slot: SlotId,
    /// Nonzero RFC 1982 version read from the slot's verified flash manifest.
    pub version: ImageVersion,
}

impl AppIdentity {
    /// Encode and seal a 15-byte identity reply frame into `out`.
    pub fn encode_into(self, out: &mut [u8; APP_ID_REPLY_LEN]) {
        let [p0, p1, p2, p3, p4] = APP_ID_FRAME_PREFIX;
        let [v0, v1, v2, v3] = self.version.to_le_bytes();
        out[2] = p0;
        out[3] = p1;
        out[4] = p2;
        out[5] = p3;
        out[6] = p4;
        out[7] = self.slot.as_u8();
        out[8] = v0;
        out[9] = v1;
        out[10] = v2;
        out[11] = v3;
        seal_frame(out);
    }

    /// Build a sealed 15-byte identity reply frame.
    #[must_use]
    pub fn encode(self) -> [u8; APP_ID_REPLY_LEN] {
        let mut out = [0u8; APP_ID_REPLY_LEN];
        self.encode_into(&mut out);
        out
    }
}

/// Decode an [`AppIdentity`] from an already CRC-validated 10-byte payload.
#[must_use]
pub const fn decode_app_id_reply_payload(
    payload: &[u8; APP_ID_REPLY_PAYLOAD_LEN],
) -> Option<AppIdentity> {
    if payload[0] != APP_ID_FRAME_PREFIX[0]
        || payload[1] != APP_ID_FRAME_PREFIX[1]
        || payload[2] != APP_ID_FRAME_PREFIX[2]
        || payload[3] != APP_ID_FRAME_PREFIX[3]
        || payload[4] != APP_ID_FRAME_PREFIX[4]
    {
        return None;
    }
    let Some(slot) = SlotId::try_from_u8(payload[5]) else {
        return None;
    };
    let Some(version) = ImageVersion::try_new(u32::from_le_bytes([
        payload[6], payload[7], payload[8], payload[9],
    ])) else {
        return None;
    };
    Some(AppIdentity { slot, version })
}

/// Validate framing, CRC-16, prefix, slot, and nonzero version on a 15-byte reply.
#[must_use]
pub fn decode_app_id_reply(frame: &[u8; APP_ID_REPLY_LEN]) -> Option<AppIdentity> {
    let payload: &[u8; APP_ID_REPLY_PAYLOAD_LEN] =
        vesc_protocol::parse_short_frame(frame)?.try_into().ok()?;
    decode_app_id_reply_payload(payload)
}

/// Verify a slot's full manifest + body + CRC-16 (and HMAC on host builds) and
/// return its [`AppIdentity`].
#[must_use]
pub fn verify_slot_identity(
    key: &super::Key,
    slot: SlotId,
    slot_bytes: &[u8; SLOT_SIZE],
) -> Option<AppIdentity> {
    let version = verify_slot_view(key, slot, SlotView::from_slot(slot_bytes))?;
    Some(AppIdentity { slot, version })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::{ProvisionedKey, package_slot};

    #[test]
    fn app_id_query_and_reply_roundtrip_and_reject_invalid() {
        assert_eq!(
            vesc_protocol::parse_short_frame(&APP_ID_QUERY_FRAME),
            Some(&APP_ID_FRAME_PREFIX[..])
        );
        assert_ne!(APP_ID_QUERY_FRAME, crate::recovery::BENCH_REBOOT_FRAME);

        let id = AppIdentity {
            slot: SlotId::B,
            version: ImageVersion::try_new(0x0102_0304).unwrap(),
        };
        let frame = id.encode();
        assert_eq!(decode_app_id_reply(&frame), Some(id));

        // Zero version rejected.
        let mut zero_ver = frame;
        zero_ver[8..12].fill(0);
        assert!(vesc_protocol::seal_short_frame(&mut zero_ver));
        assert_eq!(decode_app_id_reply(&zero_ver), None);

        // Invalid slot rejected.
        let mut bad_slot = frame;
        bad_slot[7] = 2;
        assert!(vesc_protocol::seal_short_frame(&mut bad_slot));
        assert_eq!(decode_app_id_reply(&bad_slot), None);

        // Wrong prefix rejected.
        let mut bad_prefix = frame;
        bad_prefix[6] = 2;
        assert!(vesc_protocol::seal_short_frame(&mut bad_prefix));
        assert_eq!(decode_app_id_reply(&bad_prefix), None);

        // Bad CRC rejected.
        let mut bad_crc = frame;
        bad_crc[12] ^= 0x55;
        assert_eq!(decode_app_id_reply(&bad_crc), None);
    }

    #[test]
    fn verify_slot_identity_checks_slot_binding_and_corruption() {
        let key = ProvisionedKey::try_new([0x33; 32]).unwrap();
        let mut app = [0u8; 256];
        app[0..4].copy_from_slice(&crate::recovery::INITIAL_MSP.to_le_bytes());
        let reset = SlotId::A.base() + 201;
        app[4..8].copy_from_slice(&reset.to_le_bytes());
        let slot_a =
            package_slot(&key, SlotId::A, ImageVersion::try_new(7).unwrap(), &app).unwrap();

        assert_eq!(
            verify_slot_identity(key.as_bytes(), SlotId::A, &slot_a),
            Some(AppIdentity {
                slot: SlotId::A,
                version: ImageVersion::try_new(7).unwrap(),
            })
        );
        // Wrong slot base must fail.
        assert_eq!(
            verify_slot_identity(key.as_bytes(), SlotId::B, &slot_a),
            None
        );
        // Corrupt body must fail.
        let mut corrupt = slot_a;
        corrupt[200] ^= 1;
        assert_eq!(
            verify_slot_identity(key.as_bytes(), SlotId::A, &corrupt),
            None
        );
    }
}
