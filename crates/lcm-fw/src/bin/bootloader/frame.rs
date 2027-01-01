//! Aligned UART frame storage shared by the installer and transport.
use hk32f030m::{PAGE_SIZE, hal::flash::FlashPage};
use lcm_protocol::update::RESPONSE_LEN;

const DATA_OFFSET: usize = 13;

/// `buf[1..5]` is at offset 4, `buf[5..9]` is at offset 8, `buf[9..13]` (`rawver`)
/// is at offset 12, and `buf[13..141]` (`data`) is at offset 16, so all header words
/// and page data are 4-byte aligned on Cortex-M0 (eliminating `__aeabi_uread4`).
#[repr(C, align(4))]
pub(super) struct RxFrame {
    _pad: [u8; 3],
    pub(super) buf: [u8; RESPONSE_LEN],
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
    assert!((core::mem::offset_of!(RxFrame, buf) + 1) == 4);
    assert!((core::mem::offset_of!(RxFrame, buf) + 5) == 8);
    assert!((core::mem::offset_of!(RxFrame, buf) + 9) == 12);
    assert!((core::mem::offset_of!(RxFrame, buf) + DATA_OFFSET) == 16);
};

impl RxFrame {
    #[inline(always)]
    pub(super) fn read_word<const BYTE_OFF: usize>(&self) -> u32 {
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
    pub(super) fn write_word<const BYTE_OFF: usize>(&mut self, val: u32) {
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

    #[inline(always)]
    pub(super) fn rawver(&self) -> u32 {
        self.read_word::<12>()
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
}

#[inline(always)]
pub(super) fn init_work_ff(slot: &mut core::mem::MaybeUninit<WorkBuf>) -> &mut WorkBuf {
    let ptr = slot.as_mut_ptr().cast::<u32>();
    let mut i = 0usize;
    loop {
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "volatile word init avoids __aeabi_memset*"
        )]
        // SAFETY: `WorkBuf` is 4-byte aligned plain-byte storage of `WORK_WORDS * 4` bytes;
        // volatile word stores initialize every byte to `0xff` without linking `__aeabi_memset*`.
        unsafe {
            ptr.add(i).write_volatile(u32::MAX)
        };
        i += 1;
        if i == WORK_WORDS {
            break;
        }
    }
    #[expect(unsafe_code, reason = "all bytes of WorkBuf initialized above")]
    // SAFETY: every byte of `WorkBuf` has been initialized to `0xff`.
    unsafe {
        slot.assume_init_mut()
    }
}
