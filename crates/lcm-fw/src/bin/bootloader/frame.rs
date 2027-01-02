//! Aligned UART frame storage shared by the installer and transport.
use core::mem::MaybeUninit;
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
    start: [MaybeUninit<u8>; 4],
    prefix: u32,
    page_header: PageHeader,
    version: u32,
    data: FlashPage,
    trailer: [MaybeUninit<u8>; 4],
}

/// The transport only borrows a typed reply once all wire bytes are present.
#[repr(C, align(4))]
pub(super) struct FrameBuffer {
    padding: [MaybeUninit<u8>; WIRE_OFFSET],
    wire: [MaybeUninit<u8>; RESPONSE_LEN],
}

const _: () = {
    use core::mem::{offset_of, size_of};

    assert!(size_of::<FrameBuffer>() == size_of::<RxFrame>());
    assert!(core::mem::align_of::<FrameBuffer>() == core::mem::align_of::<RxFrame>());
    assert!(offset_of!(FrameBuffer, wire) == WIRE_OFFSET);
    assert!(offset_of!(RxFrame, prefix) == WIRE_OFFSET + 1);
    assert!(offset_of!(RxFrame, page_header) == WIRE_OFFSET + 5);
    assert!(offset_of!(RxFrame, version) == WIRE_OFFSET + 9);
    assert!(offset_of!(RxFrame, data) == WIRE_OFFSET + DATA_OFFSET);
    assert!(offset_of!(RxFrame, trailer) == WIRE_OFFSET + DATA_OFFSET + PAGE_SIZE);
    assert!(WIRE_OFFSET + RESPONSE_LEN <= size_of::<RxFrame>());
    assert!(size_of::<RxFrame>() == offset_of!(RxFrame, trailer) + size_of::<[u8; 4]>());
};

impl FrameBuffer {
    pub(super) const fn new() -> Self {
        Self {
            padding: [MaybeUninit::uninit(); WIRE_OFFSET],
            wire: [MaybeUninit::uninit(); RESPONSE_LEN],
        }
    }

    /// # Safety
    /// The last read_response must have completed without intervening writes.
    #[expect(
        unsafe_code,
        reason = "borrow the response for the lifetime of the original buffer"
    )]
    pub(super) unsafe fn received(&self) -> &RxFrame {
        // SAFETY: read_response filled the entire wire portion. The rest is MaybeUninit.
        unsafe { &*core::ptr::from_ref(self).cast::<RxFrame>() }
    }

    /// Requests occupy the first 16 wire bytes. Leave all other storage untouched.
    #[expect(
        unsafe_code,
        reason = "the header and checksum writes cover exactly the request"
    )]
    pub(super) fn prepare_request(&mut self, page: PageHeader, version: u32) -> &[u8] {
        let (header, trailer) = self.wire[..REQUEST_LEN].split_at_mut(REQUEST_CHECKSUM_OFFSET);
        let wire = header.write_copy_of_slice(&[0; REQUEST_CHECKSUM_OFFSET]);
        wire[0] = FRAME_START;
        wire[1..5].copy_from_slice(&first_header_word(REQUEST_LEN).to_le_bytes());
        wire[5..9].copy_from_slice(&page.0.to_le_bytes());
        wire[9..REQUEST_CHECKSUM_OFFSET].copy_from_slice(&version.to_le_bytes());
        let checksum = crc16_update(0, &wire[2..REQUEST_CHECKSUM_OFFSET]);
        trailer[..2].write_copy_of_slice(&checksum.to_be_bytes());
        trailer[2].write(3);
        // SAFETY: the fixed header, checksum and terminator initialize all 16 bytes.
        unsafe { self.wire[..REQUEST_LEN].assume_init_ref() }
    }

    /// Find a complete response within the input stream.
    #[inline]
    #[expect(
        unsafe_code,
        reason = "only a full wire frame exposes the initialized fields"
    )]
    pub(super) fn read_response(
        &mut self,
        mut incoming: impl Iterator<Item = RxPoll>,
    ) -> Option<&RxFrame> {
        let wire = &mut self.wire;
        let mut used = 0;
        let complete = incoming.any(|event| {
            used = match event {
                RxPoll::Empty => used,
                RxPoll::Error => 0,
                RxPoll::Byte(byte) => {
                    wire[used].write(byte);
                    if used != 0 || byte == FRAME_START {
                        used + 1
                    } else {
                        used
                    }
                }
            };
            used >= RESPONSE_LEN
        });
        // SAFETY: used reaches RESPONSE_LEN only after writing every byte in order.
        // Leading and trailing bytes outside the wire stay MaybeUninit.
        complete.then(|| unsafe { self.received() })
    }
}

impl RxFrame {
    /// Check the echoed request headers, frame terminator and response CRC.
    #[inline(always)]
    pub(super) fn has_valid_response(&self, page: PageHeader) -> bool {
        let wire = self.wire();
        self.page_header == page
            && self.prefix == const { first_header_word(RESPONSE_LEN) }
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
}
