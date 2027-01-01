//! Aligned UART frame storage shared by the installer and transport.
use hk32f030m::{
    PAGE_SIZE,
    hal::{flash::FlashPage, usart::RxPoll},
};
use lcm_protocol::update::{
    BodyPage, DONE_PAGE_INDEX, FRAME_PREFIX, MANIFEST_PAGE_INDEX, REQUEST_LEN, RESPONSE_LEN,
};
use vesc_protocol::{SHORT_FRAME_OVERHEAD, crc16_update};

const WIRE_OFFSET: usize = 3;
const DATA_OFFSET: usize = 13;
const REQUEST_CHECKSUM_OFFSET: usize = 13;
const REQUEST_END_OFFSET: usize = 15;
const RESPONSE_CRC_END: usize = RESPONSE_LEN - 1;
const FRAME_START: u8 = 2;

const fn first_header_word(frame_len: usize) -> u32 {
    let payload_len = frame_len - SHORT_FRAME_OVERHEAD;
    assert!(payload_len < 256);
    u32::from_le_bytes([
        payload_len.to_le_bytes()[0],
        FRAME_PREFIX[0],
        FRAME_PREFIX[1],
        FRAME_PREFIX[2],
    ])
}

/// The page selector before it is encoded into a UART header.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(super) struct RequestPage(u8);

impl RequestPage {
    pub(super) const MANIFEST: Self = Self(MANIFEST_PAGE_INDEX);
    pub(super) const CONFIRMATION: Self = Self(DONE_PAGE_INDEX);

    #[inline(always)]
    pub(super) const fn body(page: BodyPage) -> Self {
        Self(page.as_u8())
    }

    #[inline(always)]
    pub(super) const fn header(self) -> PageHeader {
        PageHeader(u32::from_le_bytes([
            FRAME_PREFIX[3],
            FRAME_PREFIX[4],
            0,
            self.0,
        ]))
    }
}

/// The aligned wire word containing the requested page.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PageHeader(u32);

impl PageHeader {
    #[inline(always)]
    pub(super) const fn is_confirmation(self) -> bool {
        // The page occupies the high byte, and only confirmations set its top bit.
        const CONFIRMATION_BIT: u32 = u32::from_le_bytes([0, 0, 0, 0x80]);
        self.0 & CONFIRMATION_BIT != 0
    }
}

const _: () = {
    assert!(!RequestPage::MANIFEST.header().is_confirmation());
    assert!(RequestPage::CONFIRMATION.header().is_confirmation());
    assert!(REQUEST_CHECKSUM_OFFSET + 2 == REQUEST_END_OFFSET);
    assert!(REQUEST_END_OFFSET + 1 == REQUEST_LEN);
    assert!(RESPONSE_CRC_END + 1 == RESPONSE_LEN);
};

/// The wire frame starts in the last byte of `start`; the header words
/// and payload that follow are naturally aligned for Cortex-M0.
#[repr(C)]
pub(super) struct RxFrame {
    start: [u8; 4],
    prefix: u32,
    page_header: PageHeader,
    version: u32,
    data: FlashPage,
    trailer: [u8; 4],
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
    use core::mem::{offset_of, size_of};

    assert!(offset_of!(RxFrame, prefix) == WIRE_OFFSET + 1);
    assert!(offset_of!(RxFrame, page_header) == WIRE_OFFSET + 5);
    assert!(offset_of!(RxFrame, version) == WIRE_OFFSET + 9);
    assert!(offset_of!(RxFrame, data) == WIRE_OFFSET + DATA_OFFSET);
    assert!(offset_of!(RxFrame, trailer) == WIRE_OFFSET + DATA_OFFSET + PAGE_SIZE);
    assert!(WIRE_OFFSET + RESPONSE_LEN <= size_of::<RxFrame>());
    assert!(size_of::<RxFrame>() == offset_of!(RxFrame, trailer) + size_of::<[u8; 4]>());
    assert!(size_of::<WorkBuf>().is_multiple_of(4));
};

impl RxFrame {
    /// Build the complete request in the receive buffer and return its wire bytes.
    #[inline(always)]
    pub(super) fn prepare_request(&mut self, page: PageHeader, version: u32) -> &[u8] {
        self.start[WIRE_OFFSET] = FRAME_START;
        self.prefix = const { first_header_word(REQUEST_LEN) };
        self.page_header = page;
        self.version = version;

        let wire = self.wire_mut();
        let checksum = crc16_update(0, &wire[2..REQUEST_CHECKSUM_OFFSET]);
        wire[REQUEST_CHECKSUM_OFFSET..REQUEST_END_OFFSET].copy_from_slice(&checksum.to_be_bytes());
        wire[REQUEST_END_OFFSET] = 3;

        &wire[..REQUEST_LEN]
    }

    /// Find a complete response within the input stream.
    #[inline]
    pub(super) fn read_response(&mut self, mut incoming: impl Iterator<Item = RxPoll>) -> bool {
        let mut used = 0;
        incoming
            .find(|&event| {
                used = match event {
                    RxPoll::Empty => used,
                    RxPoll::Error => 0,
                    RxPoll::Byte(byte) => {
                        self.wire_mut()[used] = byte;
                        if used != 0 || byte == FRAME_START {
                            used + 1
                        } else {
                            used
                        }
                    }
                };
                used >= RESPONSE_LEN
            })
            .is_some()
    }

    /// Check the echoed request headers, frame terminator and response CRC.
    #[inline(always)]
    pub(super) fn has_valid_response(&self, page: PageHeader) -> bool {
        let wire = self.wire();
        self.prefix == const { first_header_word(RESPONSE_LEN) }
            && self.page_header == page
            && wire[RESPONSE_LEN - 1] == 3
            && crc16_update(0, &wire[2..RESPONSE_CRC_END]) == 0
    }

    #[inline(always)]
    pub(super) fn echoed_version(&self) -> u32 {
        self.version
    }

    #[inline(always)]
    pub(super) fn data(&self) -> &FlashPage {
        &self.data
    }

    #[inline(always)]
    fn wire(&self) -> &[u8; RESPONSE_LEN] {
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "byte view of the checked frame layout"
        )]
        // SAFETY: layout assertions bound the wire bytes to initialized, padding-free storage.
        unsafe {
            &*core::ptr::from_ref(self)
                .cast::<u8>()
                .add(WIRE_OFFSET)
                .cast()
        }
    }

    #[inline(always)]
    fn wire_mut(&mut self) -> &mut [u8; RESPONSE_LEN] {
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "exclusive byte view of the checked frame layout"
        )]
        // SAFETY: the layout bounds the wire bytes within self. All bit patterns are
        // valid for the header words, page and byte arrays, and the borrow is exclusive.
        unsafe {
            &mut *core::ptr::from_mut(self)
                .cast::<u8>()
                .add(WIRE_OFFSET)
                .cast()
        }
    }
}

#[inline(always)]
pub(super) fn init_work_ff(slot: &mut core::mem::MaybeUninit<WorkBuf>) -> &mut WorkBuf {
    const {
        assert!(WORK_WORDS > 0);
    }
    let ptr = slot.as_mut_ptr().cast::<u32>();
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "volatile word init avoids __aeabi_memset*"
    )]
    // SAFETY: `WorkBuf` is 4-byte aligned plain-byte storage of `WORK_WORDS * 4` bytes;
    // volatile word stores initialize every byte to `0xff` without linking `__aeabi_memset*`.
    unsafe {
        let mut word = 0usize;
        loop {
            ptr.add(word).write_volatile(u32::MAX);
            word += 1;
            if word == WORK_WORDS {
                break;
            }
        }
    }
    #[expect(unsafe_code, reason = "all bytes of WorkBuf initialized above")]
    // SAFETY: every byte of `WorkBuf` has been initialized to `0xff`.
    unsafe {
        slot.assume_init_mut()
    }
}
