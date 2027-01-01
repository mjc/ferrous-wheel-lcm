//! Aligned UART frame storage shared by the installer and transport.
use hk32f030m::{PAGE_SIZE, hal::flash::FlashPage};
use lcm_protocol::update::{FRAME_PREFIX, REQUEST_LEN, RESPONSE_LEN};
use vesc_protocol::crc16_update;

const HEADER_WORD_1_OFFSET: usize = 4;
const HEADER_WORD_2_OFFSET: usize = 8;
const ECHOED_VERSION_OFFSET: usize = 12;
const DATA_OFFSET: usize = 13;
const REQUEST_CHECKSUM_OFFSET: usize = 13;
const REQUEST_END_OFFSET: usize = 15;
const RESPONSE_CRC_END: usize = RESPONSE_LEN - 1;

const HEADER_WORD_1_TX: u32 =
    u32::from_le_bytes([11, FRAME_PREFIX[0], FRAME_PREFIX[1], FRAME_PREFIX[2]]);
// RX header byte 1 is 139 instead of TX byte 11; 139 - 11 == 128.
const HEADER_WORD_1_RX_DELTA: u32 = 139 - 11;
const HEADER_WORD_2_PREFIX: u32 = u32::from_le_bytes([FRAME_PREFIX[3], FRAME_PREFIX[4], 0, 0]);

const _: () = {
    assert!(REQUEST_CHECKSUM_OFFSET + 2 == REQUEST_END_OFFSET);
    assert!(REQUEST_END_OFFSET + 1 == REQUEST_LEN);
    assert!(RESPONSE_CRC_END + 1 == RESPONSE_LEN);
    assert!(HEADER_WORD_1_OFFSET.is_multiple_of(4));
    assert!(HEADER_WORD_2_OFFSET.is_multiple_of(4));
    assert!(ECHOED_VERSION_OFFSET.is_multiple_of(4));
};

/// `buf[1..5]` is at offset 4, `buf[5..9]` is at offset 8, `buf[9..13]` (`echoed_version`)
/// is at offset 12, and `buf[13..141]` (`data`) is at offset 16, so all header words
/// and page data are 4-byte aligned on Cortex-M0 (eliminating `__aeabi_uread4`).
#[repr(C, align(4))]
pub(super) struct RxFrame {
    _pad: [u8; 3],
    buf: [u8; RESPONSE_LEN],
}

/// Two frames in SRAM: `rx1` (at offset 0 for immediate word loads) starts all `0xff`
/// to invalidate the manifest page and then receives body pages, while `rx0` receives
/// and preserves the manifest page without copying.
#[repr(C, align(4))]
pub(super) struct WorkBuf {
    pub(super) rx1: RxFrame,
    pub(super) rx0: RxFrame,
}

const WORK_WORDS: usize = core::mem::size_of::<WorkBuf>() / 4;

const _: () = {
    assert!(DATA_OFFSET + PAGE_SIZE <= RESPONSE_LEN);
    assert!(core::mem::size_of::<WorkBuf>().is_multiple_of(4));
    assert!(core::mem::offset_of!(RxFrame, buf) == 3);
    assert!((core::mem::offset_of!(RxFrame, buf) + 1) == HEADER_WORD_1_OFFSET);
    assert!((core::mem::offset_of!(RxFrame, buf) + 5) == HEADER_WORD_2_OFFSET);
    assert!((core::mem::offset_of!(RxFrame, buf) + 9) == ECHOED_VERSION_OFFSET);
    assert!((core::mem::offset_of!(RxFrame, buf) + DATA_OFFSET) == 16);
};

impl RxFrame {
    /// Build the complete request in the receive buffer and return its wire bytes.
    #[inline(always)]
    pub(super) fn prepare_request(&mut self, page: u8, version: u32) -> &[u8] {
        self.buf[0] = 2;
        self.write_word::<HEADER_WORD_1_OFFSET>(HEADER_WORD_1_TX);
        let header_word_2 = HEADER_WORD_2_PREFIX | (u32::from(page) << 24);
        self.write_word::<HEADER_WORD_2_OFFSET>(header_word_2);
        self.write_word::<ECHOED_VERSION_OFFSET>(version);

        let checksum = crc16_update(0, &self.buf[2..REQUEST_CHECKSUM_OFFSET]);
        self.buf[REQUEST_CHECKSUM_OFFSET..REQUEST_END_OFFSET]
            .copy_from_slice(&checksum.to_be_bytes());
        self.buf[REQUEST_END_OFFSET] = 3;

        &self.buf[..REQUEST_LEN]
    }

    /// Add a byte to the response, resynchronizing at the frame start marker.
    #[inline(always)]
    pub(super) fn push_response_byte(&mut self, used: usize, byte: u8) -> usize {
        self.buf[used] = byte;
        if used != 0 || byte == 2 {
            used + 1
        } else {
            used
        }
    }

    /// Check the echoed request headers, frame terminator and response CRC.
    #[inline(always)]
    pub(super) fn has_valid_response(&self, page: u8) -> bool {
        let header_word_2 = HEADER_WORD_2_PREFIX | (u32::from(page) << 24);
        self.read_word::<HEADER_WORD_1_OFFSET>() == HEADER_WORD_1_TX + HEADER_WORD_1_RX_DELTA
            && self.read_word::<HEADER_WORD_2_OFFSET>() == header_word_2
            && self.buf[RESPONSE_LEN - 1] == 3
            && crc16_update(0, &self.buf[2..RESPONSE_CRC_END]) == 0
    }

    #[inline(always)]
    pub(super) fn echoed_version(&self) -> u32 {
        self.read_word::<ECHOED_VERSION_OFFSET>()
    }

    #[inline(always)]
    pub(super) fn data(&self) -> &FlashPage {
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "4-byte aligned FlashPage view of RxFrame data"
        )]
        // SAFETY: `offset_of!(RxFrame, buf) + DATA_OFFSET == 16` is 4-byte aligned and
        // `DATA_OFFSET + PAGE_SIZE == 141 <= RESPONSE_LEN`.
        unsafe {
            &*self.buf.as_ptr().add(DATA_OFFSET).cast::<FlashPage>()
        }
    }

    #[inline(always)]
    fn read_word<const BYTE_OFF: usize>(&self) -> u32 {
        const {
            assert!(BYTE_OFF.is_multiple_of(4));
            assert!(
                BYTE_OFF >= 4 && BYTE_OFF + 4 <= core::mem::offset_of!(Self, buf) + RESPONSE_LEN
            );
        }
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "aligned word load inside RxFrame"
        )]
        // SAFETY: `BYTE_OFF` is 4-byte aligned and within `Self`.
        unsafe {
            core::ptr::read(
                core::ptr::from_ref(self)
                    .cast::<u8>()
                    .add(BYTE_OFF)
                    .cast::<u32>(),
            )
        }
    }

    #[inline(always)]
    fn write_word<const BYTE_OFF: usize>(&mut self, val: u32) {
        const {
            assert!(BYTE_OFF.is_multiple_of(4));
            assert!(
                BYTE_OFF >= 4 && BYTE_OFF + 4 <= core::mem::offset_of!(Self, buf) + RESPONSE_LEN
            );
        }
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "aligned word store inside RxFrame"
        )]
        // SAFETY: `BYTE_OFF` is 4-byte aligned and within `Self`.
        unsafe {
            core::ptr::write(
                core::ptr::from_mut(self)
                    .cast::<u8>()
                    .add(BYTE_OFF)
                    .cast::<u32>(),
                val,
            )
        }
    }
}

#[inline(always)]
pub(super) fn init_work_ff(slot: &mut core::mem::MaybeUninit<WorkBuf>) -> &mut WorkBuf {
    let ptr = slot.as_mut_ptr().cast::<u32>();
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "volatile word init avoids __aeabi_memset*"
    )]
    // SAFETY: `WorkBuf` is 4-byte aligned plain-byte storage of `WORK_WORDS * 4` bytes;
    // volatile word stores initialize every byte to `0xff` without linking `__aeabi_memset*`.
    unsafe {
        for word in 0..WORK_WORDS {
            ptr.add(word).write_volatile(u32::MAX);
        }
    }
    #[expect(unsafe_code, reason = "all bytes of WorkBuf initialized above")]
    // SAFETY: every byte of `WorkBuf` has been initialized to `0xff`.
    unsafe {
        slot.assume_init_mut()
    }
}
