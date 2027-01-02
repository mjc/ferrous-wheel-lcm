//! Aligned UART frame storage shared by the installer and transport.
use super::transport::{Transport, TransportError};
use core::{iter::RepeatN, mem::MaybeUninit};
use hk32f030m::{
    PAGE_SIZE,
    hal::{flash::FlashPage, usart::RxPoll},
};
use lcm_protocol::update::{
    BodyPage, CONFIRM_LEN, DONE_PAGE_INDEX, FRAME_PREFIX, MANIFEST_PAGE_INDEX, REQUEST_LEN,
    REQUEST_PAYLOAD_LEN, RESPONSE_LEN,
};
use vesc_protocol::{SHORT_FRAME_OVERHEAD, crc16_update};

const WIRE_OFFSET: usize = size_of::<u32>() - 1;
const DATA_OFFSET: usize = 2 + REQUEST_PAYLOAD_LEN;
const RESPONSE_CRC_END: usize = RESPONSE_LEN - 1;
const FRAME_START: u8 = 2;
const FRAME_END: u8 = 3;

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
    const CONFIRMATION: Self = Self(DONE_PAGE_INDEX);

    #[inline(always)]
    pub(super) const fn body(page: BodyPage) -> Self {
        Self(page.as_u8())
    }

    #[inline(always)]
    const fn header(self) -> PageHeader {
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
struct PageHeader(u32);

impl PageHeader {
    #[inline(always)]
    const fn is_confirmation(self) -> bool {
        // The page occupies the high byte, and only confirmations set its top bit.
        const CONFIRMATION_BIT: u32 = u32::from_le_bytes([0, 0, 0, 0x80]);
        self.0 & CONFIRMATION_BIT != 0
    }
}

const _: () = {
    assert!(!RequestPage::MANIFEST.header().is_confirmation());
    assert!(RequestPage::CONFIRMATION.header().is_confirmation());
    assert!(CONFIRM_LEN == REQUEST_LEN);
    assert!(REQUEST_LEN == REQUEST_PAYLOAD_LEN + SHORT_FRAME_OVERHEAD);
    assert!(REQUEST_LEN == DATA_OFFSET + 3);
    assert!(RESPONSE_LEN == REQUEST_LEN + PAGE_SIZE);
};

/// Only the bytes from `start` through `trailer` arrive on the wire.
#[repr(C)]
pub(super) struct RxFrame {
    padding: [MaybeUninit<u8>; WIRE_OFFSET],
    start: u8,
    prefix: u32,
    page_header: PageHeader,
    version: u32,
    data: FlashPage,
    trailer: [u8; 3],
}

/// The transport only borrows a typed reply once all wire bytes are present.
#[repr(C, align(4))]
pub(super) struct FrameBuffer {
    padding: [MaybeUninit<u8>; WIRE_OFFSET],
    wire: [MaybeUninit<u8>; RESPONSE_LEN],
}

const _: () = {
    use core::mem::offset_of;

    assert!(size_of::<FrameBuffer>() == size_of::<RxFrame>());
    assert!(core::mem::align_of::<FrameBuffer>() == core::mem::align_of::<RxFrame>());
    assert!(offset_of!(FrameBuffer, wire) == WIRE_OFFSET);
    assert!(offset_of!(RxFrame, start) == WIRE_OFFSET);
    assert!(offset_of!(RxFrame, prefix) == WIRE_OFFSET + 1);
    assert!(offset_of!(RxFrame, page_header) == WIRE_OFFSET + 5);
    assert!(offset_of!(RxFrame, version) == WIRE_OFFSET + 9);
    assert!(offset_of!(RxFrame, data) == WIRE_OFFSET + DATA_OFFSET);
    assert!(offset_of!(RxFrame, trailer) == WIRE_OFFSET + DATA_OFFSET + PAGE_SIZE);
    assert!(offset_of!(RxFrame, trailer) + 3 == WIRE_OFFSET + RESPONSE_LEN);
};

// Keep the shared, out-of-line transaction's return value to one register.
#[repr(u32)]
enum WireProgress {
    TransmitTimeout,
    NextFrame,
    PageReady,
}

impl FrameBuffer {
    pub(super) const fn new() -> Self {
        Self {
            padding: [MaybeUninit::uninit(); WIRE_OFFSET],
            wire: [MaybeUninit::uninit(); RESPONSE_LEN],
        }
    }

    #[inline(always)]
    pub(super) fn request<T>(
        &mut self,
        transport: Transport<'_>,
        page: RequestPage,
        version: u32,
        remaining: &mut RepeatN<()>,
        mut accept: impl FnMut(&RxFrame) -> Option<T>,
    ) -> Result<(&RxFrame, T), TransportError> {
        let value = remaining
            .find_map(|()| match self.drive_wire(transport, page, version) {
                WireProgress::TransmitTimeout => Some(Err(TransportError::TransmitTimeout)),
                WireProgress::NextFrame => None,
                WireProgress::PageReady => {
                    #[expect(
                        unsafe_code,
                        reason = "only a validated response exposes a typed frame"
                    )]
                    // SAFETY: PageReady follows a full validated wire write; layout
                    // assertions place every typed RxFrame field inside the wire slice.
                    let reply = unsafe { &*core::ptr::from_ref(self).cast::<RxFrame>() };
                    accept(reply).map(Ok)
                }
            })
            .unwrap_or(Err(TransportError::Exhausted))?;
        #[expect(
            unsafe_code,
            reason = "find_map stopped on the accepted response before any further writes"
        )]
        // SAFETY: no writes occur after the accepted PageReady response.
        let reply = unsafe { &*core::ptr::from_ref(self).cast::<RxFrame>() };
        Ok((reply, value))
    }

    #[inline(always)]
    pub(super) fn confirm(&mut self, transport: Transport<'_>, version: u32) -> bool {
        !matches!(
            self.drive_wire(transport, RequestPage::CONFIRMATION, version),
            WireProgress::TransmitTimeout
        )
    }

    #[inline(never)]
    fn drive_wire(
        &mut self,
        transport: Transport<'_>,
        page: RequestPage,
        version: u32,
    ) -> WireProgress {
        let page = page.header();
        let bytes = self.prepare_request(page, version);
        let incoming = match transport.send(bytes, page.is_confirmation()) {
            Err(_) => return WireProgress::TransmitTimeout,
            Ok(None) => return WireProgress::NextFrame,
            Ok(Some(incoming)) => incoming,
        };
        if self.read_response(incoming, page) {
            WireProgress::PageReady
        } else {
            WireProgress::NextFrame
        }
    }

    /// Requests occupy the first 16 wire bytes. Leave all other storage untouched.
    #[expect(
        unsafe_code,
        reason = "the header and checksum writes cover exactly the request"
    )]
    fn prepare_request(&mut self, page: PageHeader, version: u32) -> &[u8] {
        let (header, trailer) = self.wire[..REQUEST_LEN].split_at_mut(DATA_OFFSET);
        let wire = header.write_copy_of_slice(&[0; DATA_OFFSET]);
        wire[0] = FRAME_START;
        wire[1..5].copy_from_slice(&first_header_word(REQUEST_LEN).to_le_bytes());
        wire[5..9].copy_from_slice(&page.0.to_le_bytes());
        wire[9..].copy_from_slice(&version.to_le_bytes());
        let checksum = crc16_update(0, &wire[2..]);
        trailer[..2].write_copy_of_slice(&checksum.to_be_bytes());
        trailer[2].write(FRAME_END);
        // SAFETY: the fixed header, checksum and terminator initialize all 16 bytes.
        unsafe { self.wire[..REQUEST_LEN].assume_init_ref() }
    }

    /// Find a complete response within the input stream.
    #[inline]
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "only a full wire frame exposes the initialized fields"
    )]
    fn read_response(
        &mut self,
        mut incoming: impl Iterator<Item = RxPoll>,
        page: PageHeader,
    ) -> bool {
        let mut used = 0;
        let complete = {
            let wire = &mut self.wire;
            incoming.any(|event| {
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
            })
        };
        if !complete {
            return false;
        }
        // SAFETY: used reached RESPONSE_LEN after writing every byte in order.
        // Layout assertions place every typed RxFrame field inside the initialized
        // wire slice, leaving leading/trailing padding unaccessed.
        let (wire, reply) = unsafe {
            (
                self.wire.assume_init_ref(),
                &*core::ptr::from_ref(self).cast::<RxFrame>(),
            )
        };
        reply.page_header == page
            && reply.prefix == const { first_header_word(RESPONSE_LEN) }
            && wire[RESPONSE_CRC_END] == FRAME_END
            && crc16_update(0, &wire[2..RESPONSE_CRC_END]) == 0
    }
}

impl RxFrame {
    #[inline(always)]
    pub(super) fn echoed_version(&self) -> u32 {
        self.version
    }

    #[inline(always)]
    pub(super) fn data(&self) -> &FlashPage {
        &self.data
    }
}
