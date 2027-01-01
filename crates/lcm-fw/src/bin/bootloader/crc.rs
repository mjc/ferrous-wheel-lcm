/// Non-empty CRC-16/XMODEM helper returning a masked `u16` (saves the empty-slice
/// check and caller `uxth` compared to `vesc_protocol::crc16_update`).
///
/// # Safety
/// The input must be non-empty.
#[inline(never)]
#[expect(unsafe_code, reason = "the helper requires non-empty input")]
pub(super) unsafe fn crc16(mut crc: u32, bytes: &[u8]) -> u32 {
    let mut ptr = bytes.as_ptr();
    let end = ptr.wrapping_add(bytes.len());
    loop {
        #[expect(unsafe_code, reason = "non-empty slice read avoids length check")]
        // SAFETY: every caller passes a non-empty slice (`len >= 11`).
        let b = u32::from(unsafe { *ptr });
        let mut x = ((crc >> 8) ^ b) & 0xff;
        x ^= x >> 4;
        crc = ((crc << 8) ^ (x << 12) ^ (x << 5) ^ x) & 0xffff;
        ptr = ptr.wrapping_add(1);
        if ptr == end {
            return crc;
        }
    }
}
