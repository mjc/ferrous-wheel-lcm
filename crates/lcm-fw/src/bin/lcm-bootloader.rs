//! Single-slot recovery bootloader for HK32F030M.
#![cfg_attr(target_os = "none", no_std, no_main)]
#![cfg_attr(
    not(test),
    deny(
        clippy::as_conversions,
        clippy::cast_lossless,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )
)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
mod target {
    use hk32f030m::PAGE_SIZE;
    use hk32f030m::hal::{
        clock::BootPeripherals,
        flash::{self, FlashProgramResult, RamcodeReady},
        gpio,
        iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
        mmio, system,
        time::MillisecondTick,
        usart::{RxPoll, Uart1Ready},
        ws2812,
    };
    use hk32f030m::memory::HSI_TRIM_ADDR;
    use hk32f030m::regs::{
        AlternateFunction, BaudDivider, FLASH_CTRL_BASE, GPIO_AFRL, GPIO_LCKR, GPIO_LCKR_ALL_PINS,
        GPIO_LCKR_LOCK_KEY, GPIO_MODER, GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR, GPIOA_BASE,
        GPIOB_BASE, GPIOC_BASE, GPIOD_BASE, IWDG_BASE, IWDG_KEY_RELOAD, IWDG_KEY_START,
        IWDG_KEY_UNLOCK, IWDG_KR, IWDG_SR_ADDR, OutputSpeed, OutputType, Pin, PinMode, PortConfig,
        Pull, RCC_BASE, RegisterUpdate, SysTickReload, USART1_BASE, flash as flash_regs,
        is_swd_safe_1bit, is_swd_safe_2bit, is_swd_safe_afrl, iwdg, rcc, usart1,
    };
    use lcm_fw::board::{PowerButton, StatusLed, TX_TIMEOUT_MS};
    use lcm_fw::signal::{ActiveInput, ActiveOutput};
    use lcm_protocol::update::{
        APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_CODE_OFFSET, APP_WRITABLE_MASK,
        BL_SLOT_A_MAGIC, BL_VERSION_CURRENT, BOOTLOADER_PAGES_U8, DONE_PAGE_INDEX, FRAME_PREFIX,
        ImageVersion, MANIFEST_MAGIC, MANIFEST_PAGE_INDEX, MIN_APP_LEN, PageIndex, REQUEST_LEN,
        RESPONSE_LEN,
    };

    const MAINTENANCE_POLLS: u32 = 600;
    const RECOVERY_POLLS: u32 = 20;
    const COLD_BOOT_WAIT_MS: u32 = 500;
    const HOLD_MS: u32 = 4_000;
    const RELEASE_WAIT_MS: u32 = 10 << 10;
    const CLOCK_WAIT_LIMIT: u32 = 1 << 16;
    const RX_TIMEOUT_MS: u32 = 150;
    const MAX_DRAIN_POLLS: u32 = 64;
    const CONFIRM_COUNT: u32 = 3;
    // 12 ticks without pre-clearing SysTick COUNTFLAG guarantees >= 10 ms between confirmations.
    const CONFIRM_GAP_TICKS: u32 = 12;
    const FIELDS_LEN: usize = 24;
    const CRC_OFFSET: usize = PAGE_SIZE - 2;
    const DATA_OFFSET: usize = 13;
    const APP_CODE_OFFSET_U32: u32 = 8;
    const MIN_APP_LEN_U32: u32 = APP_CODE_OFFSET_U32 + 2;
    const IWDG_RELOAD_3S: IwdgReload = IwdgReload::new(1335);
    const AF1: AlternateFunction = AlternateFunction::Af1;
    const AF3: AlternateFunction = AlternateFunction::Af3;
    // Aligned 32-bit header words for `RxFrame` (`_pad: [u8; 3]` puts `buf[1..5]` at offset 4
    // and `buf[5..9]` at offset 8). `139 - 11 == 128`, so RX word 1 is `HDR_W1_TX + 128`.
    const HDR_W1_TX: u32 =
        u32::from_le_bytes([11, FRAME_PREFIX[0], FRAME_PREFIX[1], FRAME_PREFIX[2]]);
    const HDR_W1_RX_DELTA: u32 = 128;
    const HDR_W2_BASE: u32 = u32::from_le_bytes([FRAME_PREFIX[3], FRAME_PREFIX[4], 0, 0]);

    const _: () = {
        assert!(APP_CODE_OFFSET == 8);
        assert!(MIN_APP_LEN == 10);
        assert!(11 + HDR_W1_RX_DELTA == 139);
    };

    const PORT_A: PortConfig<GPIOA_BASE> = PortConfig::empty()
        .mode::<1>(PinMode::Output)
        .mode::<2>(PinMode::Output)
        .mode::<3>(PinMode::Output);
    const PORT_B: PortConfig<GPIOB_BASE> = PortConfig::empty()
        .alternate::<4>(AF3)
        .mode::<4>(PinMode::AlternateFunction);
    // Leave PC5 as a floating input on every board: ADV2 ties PC5 to PD2/CHG_IN,
    // and V3.4/PintV boards keep PC5 in its hardware reset Hi-Z state (never driven).
    const HEADLIGHTS: u32 = Pin::<GPIOC_BASE, 6>::new().bit() | Pin::<GPIOC_BASE, 7>::new().bit();
    const GPIOC_RESET_MASK: u32 = HEADLIGHTS;
    const PORT_C: PortConfig<GPIOC_BASE> = PortConfig::empty()
        .pull::<3>(Pull::Up)
        .mode::<3>(PinMode::Input)
        .mode::<4>(PinMode::Analog)
        .pull::<5>(Pull::None)
        .mode::<5>(PinMode::Input)
        .mode::<6>(PinMode::Output)
        .mode::<7>(PinMode::Output);
    const PORT_D: PortConfig<GPIOD_BASE> = PortConfig::empty()
        .alternate::<1>(AF1)
        .otype::<1>(OutputType::PushPull)
        .mode::<1>(PinMode::AlternateFunction)
        .mode::<2>(PinMode::Analog)
        .mode::<3>(PinMode::Analog)
        .speed::<4>(OutputSpeed::Medium)
        .mode::<4>(PinMode::Output)
        .alternate::<6>(AF1)
        .otype::<6>(OutputType::OpenDrain)
        .mode::<6>(PinMode::AlternateFunction);

    /// Packed 3-byte GPIO read-modify-write operation `[meta, clear_byte, set_byte]`:
    /// - `meta[7:6]`: port index (`0=A, 1=B, 2=C, 3=D`) -> `GPIOA_BASE | ((meta & 0xc0) << 4)`
    /// - `meta[5:2]`: register offset (`0x00..=0x3c`, aligned to 4) -> `meta & 0x3c`
    /// - `meta[1:0]`: byte lane (`0..=3`) -> `shift = (meta & 3) << 3`
    const fn gpio_rmw_op(port_idx: u8, reg_off: u32, lane: u8, update: RegisterUpdate) -> [u8; 3] {
        let port = GPIOA_BASE + (u32::from_le_bytes([port_idx, 0, 0, 0]) << 10);
        assert!(port_idx < 4);
        assert!(reg_off <= 0x3c && reg_off.is_multiple_of(4));
        assert!(lane < 4);
        let clear_bytes = update.clear().to_le_bytes();
        let set_bytes = update.set().to_le_bytes();
        let (clear, set) = match lane {
            0 => (clear_bytes[0], set_bytes[0]),
            1 => (clear_bytes[1], set_bytes[1]),
            2 => (clear_bytes[2], set_bytes[2]),
            3 => (clear_bytes[3], set_bytes[3]),
            _ => panic!("invalid byte lane"),
        };
        assert!(clear != 0);
        let shift = u32::from_le_bytes([lane, 0, 0, 0]) << 3;
        let clear32 = u32::from_le_bytes([clear, 0, 0, 0]) << shift;
        let set32 = u32::from_le_bytes([set, 0, 0, 0]) << shift;
        assert!(set32 & !clear32 == 0);
        match reg_off {
            GPIO_MODER | GPIO_OSPEEDR | GPIO_PUPDR => {
                assert!(is_swd_safe_2bit(port, clear32, set32))
            }
            GPIO_OTYPER => assert!(is_swd_safe_1bit(port, clear32, set32)),
            GPIO_AFRL => assert!(is_swd_safe_afrl(port, clear32, set32)),
            _ => panic!("unsupported GPIO RMW register offset"),
        }
        let reg_u8 = reg_off.to_le_bytes()[0];
        [(port_idx << 6) | reg_u8 | lane, clear, set]
    }

    const fn rcc_rmw_op(reg_off: u32, lane: u8, clear32: u32, set32: u32) -> [u8; 3] {
        assert!(reg_off <= 0xfc && reg_off.is_multiple_of(4));
        assert!(lane < 4);
        assert!(set32 & !clear32 == 0);
        let clear_bytes = clear32.to_le_bytes();
        let set_bytes = set32.to_le_bytes();
        let (clear, set) = match lane {
            0 => (clear_bytes[0], set_bytes[0]),
            1 => (clear_bytes[1], set_bytes[1]),
            2 => (clear_bytes[2], set_bytes[2]),
            3 => (clear_bytes[3], set_bytes[3]),
            _ => panic!("invalid byte lane"),
        };
        assert!(clear != 0);
        [reg_off.to_le_bytes()[0] | lane, clear, set]
    }

    const REG_OPS_END: u8 = 0xff;
    const RCC_OPS_START: usize = 0;
    const PRE_GPIO_START: usize = 6 * 3 + 1;
    const PRE_GPIO: &[[u8; 3]] = &[
        gpio_rmw_op(2, GPIO_PUPDR, 0, PORT_C.pupdr()),
        gpio_rmw_op(2, GPIO_PUPDR, 1, PORT_C.pupdr()),
        gpio_rmw_op(2, GPIO_MODER, 0, PORT_C.moder()),
        gpio_rmw_op(2, GPIO_MODER, 1, PORT_C.moder()),
    ];
    const POST_GPIO_START: usize = PRE_GPIO_START + PRE_GPIO.len() * 3 + 1;
    const REG_OPS_LEN: usize = POST_GPIO_START + 9 * 3 + 1;
    const REG_OPS: [u8; REG_OPS_LEN] = {
        let rcc_ops: [[u8; 3]; 6] = [
            rcc_rmw_op(
                rcc::FLASH_CLK_DIV,
                1,
                rcc::FLASH_CLK_DIV_MASK,
                rcc::FLASH_CLK_DIV_8,
            ),
            rcc_rmw_op(rcc::CFGR, 0, rcc::CFGR_HSI_PRESCALER_MASK, 0),
            rcc_rmw_op(rcc::CFGR, 1, rcc::CFGR_HSI_PRESCALER_MASK, 0),
            rcc_rmw_op(rcc::CFGR3, 0, rcc::CFGR3_USART1SW_MASK, 0),
            rcc_rmw_op(
                rcc::AHBENR,
                2,
                rcc::AHBENR_GPIOA_TO_D,
                rcc::AHBENR_GPIOA_TO_D,
            ),
            rcc_rmw_op(rcc::APB2ENR, 1, rcc::APB2ENR_USART1, rcc::APB2ENR_USART1),
        ];
        let post_ops: [[u8; 3]; 9] = [
            gpio_rmw_op(0, GPIO_MODER, 0, PORT_A.moder()),
            gpio_rmw_op(1, GPIO_AFRL, 2, PORT_B.afrl()),
            gpio_rmw_op(1, GPIO_MODER, 1, PORT_B.moder()),
            gpio_rmw_op(3, GPIO_AFRL, 0, PORT_D.afrl()),
            gpio_rmw_op(3, GPIO_AFRL, 3, PORT_D.afrl()),
            gpio_rmw_op(3, GPIO_OTYPER, 0, PORT_D.otyper()),
            gpio_rmw_op(3, GPIO_OSPEEDR, 1, PORT_D.ospeedr()),
            gpio_rmw_op(3, GPIO_MODER, 0, PORT_D.moder()),
            gpio_rmw_op(3, GPIO_MODER, 1, PORT_D.moder()),
        ];
        let mut flat = [REG_OPS_END; REG_OPS_LEN];
        let mut out = 0usize;
        let mut i = 0usize;
        while i < rcc_ops.len() {
            assert!(rcc_ops[i][0] != REG_OPS_END);
            flat[out] = rcc_ops[i][0];
            flat[out + 1] = rcc_ops[i][1];
            flat[out + 2] = rcc_ops[i][2];
            out += 3;
            i += 1;
        }
        out += 1; // REG_OPS_END sentinel
        assert!(out == PRE_GPIO_START);
        i = 0;
        while i < PRE_GPIO.len() {
            assert!(PRE_GPIO[i][0] != REG_OPS_END);
            flat[out] = PRE_GPIO[i][0];
            flat[out + 1] = PRE_GPIO[i][1];
            flat[out + 2] = PRE_GPIO[i][2];
            out += 3;
            i += 1;
        }
        out += 1; // REG_OPS_END sentinel
        assert!(out == POST_GPIO_START);
        i = 0;
        while i < post_ops.len() {
            assert!(post_ops[i][0] != REG_OPS_END);
            flat[out] = post_ops[i][0];
            flat[out + 1] = post_ops[i][1];
            flat[out + 2] = post_ops[i][2];
            out += 3;
            i += 1;
        }
        assert!(out + 1 == REG_OPS_LEN);
        flat
    };

    const fn verify_reg_ops(
        ops: &[u8],
        start: usize,
        want_tag: u8,
        want_clear: u32,
        want_set: u32,
    ) {
        let mut clear = 0u32;
        let mut set = 0u32;
        let mut i = start;
        while ops[i] != REG_OPS_END {
            let meta = ops[i];
            let c = ops[i + 1];
            let s = ops[i + 2];
            if meta & 0xfc == want_tag {
                let shift = u32::from_le_bytes([meta & 3, 0, 0, 0]) << 3;
                clear |= u32::from_le_bytes([c, 0, 0, 0]) << shift;
                set |= u32::from_le_bytes([s, 0, 0, 0]) << shift;
            }
            i += 3;
        }
        assert!(clear == want_clear && set == want_set);
    }

    const _: () = {
        verify_reg_ops(
            &REG_OPS,
            RCC_OPS_START,
            rcc::FLASH_CLK_DIV.to_le_bytes()[0],
            rcc::FLASH_CLK_DIV_MASK,
            rcc::FLASH_CLK_DIV_8,
        );
        verify_reg_ops(
            &REG_OPS,
            RCC_OPS_START,
            rcc::CFGR.to_le_bytes()[0],
            rcc::CFGR_HSI_PRESCALER_MASK,
            0,
        );
        verify_reg_ops(
            &REG_OPS,
            RCC_OPS_START,
            rcc::CFGR3.to_le_bytes()[0],
            rcc::CFGR3_USART1SW_MASK,
            0,
        );
        verify_reg_ops(
            &REG_OPS,
            RCC_OPS_START,
            rcc::AHBENR.to_le_bytes()[0],
            rcc::AHBENR_GPIOA_TO_D,
            rcc::AHBENR_GPIOA_TO_D,
        );
        verify_reg_ops(
            &REG_OPS,
            RCC_OPS_START,
            rcc::APB2ENR.to_le_bytes()[0],
            rcc::APB2ENR_USART1,
            rcc::APB2ENR_USART1,
        );
        verify_reg_ops(
            &REG_OPS,
            PRE_GPIO_START,
            (2 << 6) | GPIO_PUPDR.to_le_bytes()[0],
            PORT_C.pupdr().clear(),
            PORT_C.pupdr().set(),
        );
        verify_reg_ops(
            &REG_OPS,
            PRE_GPIO_START,
            (2 << 6) | GPIO_MODER.to_le_bytes()[0],
            PORT_C.moder().clear(),
            PORT_C.moder().set(),
        );
        verify_reg_ops(
            &REG_OPS,
            POST_GPIO_START,
            GPIO_MODER.to_le_bytes()[0],
            PORT_A.moder().clear(),
            PORT_A.moder().set(),
        );
        verify_reg_ops(
            &REG_OPS,
            POST_GPIO_START,
            (1 << 6) | GPIO_AFRL.to_le_bytes()[0],
            PORT_B.afrl().clear(),
            PORT_B.afrl().set(),
        );
        verify_reg_ops(
            &REG_OPS,
            POST_GPIO_START,
            (1 << 6) | GPIO_MODER.to_le_bytes()[0],
            PORT_B.moder().clear(),
            PORT_B.moder().set(),
        );
        verify_reg_ops(
            &REG_OPS,
            POST_GPIO_START,
            (3 << 6) | GPIO_AFRL.to_le_bytes()[0],
            PORT_D.afrl().clear(),
            PORT_D.afrl().set(),
        );
        verify_reg_ops(
            &REG_OPS,
            POST_GPIO_START,
            (3 << 6) | GPIO_OTYPER.to_le_bytes()[0],
            PORT_D.otyper().clear(),
            PORT_D.otyper().set(),
        );
        verify_reg_ops(
            &REG_OPS,
            POST_GPIO_START,
            (3 << 6) | GPIO_OSPEEDR.to_le_bytes()[0],
            PORT_D.ospeedr().clear(),
            PORT_D.ospeedr().set(),
        );
        verify_reg_ops(
            &REG_OPS,
            POST_GPIO_START,
            (3 << 6) | GPIO_MODER.to_le_bytes()[0],
            PORT_D.moder().clear(),
            PORT_D.moder().set(),
        );
    };

    /// Apply sentinel-terminated packed byte-lane RMW operations starting at `REG_OPS[start]`.
    /// Passing `start` in `r0` (not `base`) also avoids false matches in the static Thumb-1
    /// auditor's `write_reg(r0=addr, r1=val)` helper heuristic.
    /// For `GPIOA_BASE` (`0x4800_0000`), `(base >> 25) & 4 == 4` shifts `meta[7:6]` left by 4
    /// (`port << 10`); for `RCC_BASE` (`0x4002_1000`), `(base >> 25) & 4 == 0`.
    #[inline(never)]
    unsafe fn apply_reg_ops(start: usize, base: u32) {
        const {
            assert!((GPIOA_BASE >> 25) & 4 == 4);
            assert!((RCC_BASE >> 25) & 4 == 0);
        }
        let hi_shift = (base >> 25) & 4;
        // SAFETY: callers only pass `RCC_OPS_START`, `PRE_GPIO_START`, or `POST_GPIO_START`,
        // each terminated by `REG_OPS_END` within `REG_OPS` and verified at compile time.
        unsafe {
            let mut ptr = REG_OPS.as_ptr().add(start);
            loop {
                let m = *ptr;
                if m == REG_OPS_END {
                    break;
                }
                let m32 = u32::from(m);
                let c = u32::from(*ptr.add(1));
                let s = u32::from(*ptr.add(2));
                ptr = ptr.add(3);
                let addr = base | ((m32 & 0xc0) << hi_shift) | (m32 & 0x3c);
                let shift = (m32 & 3) << 3;
                mmio::write(addr, (mmio::read(addr) & !(c << shift)) | (s << shift));
            }
        }
    }

    hk32f030m::boot_bl_image!(
        magic = BL_SLOT_A_MAGIC,
        bl_version = BL_VERSION_CURRENT,
        app_start_page = BOOTLOADER_PAGES_U8,
        entry = bootloader_main,
    );
    mod ramcode {
        hk32f030m::flash_ramcode!();
    }

    #[inline(never)]
    fn replace_page(ramcode: &RamcodeReady, page: PageIndex, data: &AlignedPage) -> bool {
        const {
            assert!(core::mem::align_of::<AlignedPage>() >= core::mem::align_of::<u16>());
            assert!(
                core::mem::size_of::<AlignedPage>() == core::mem::size_of::<[u16; PAGE_SIZE / 2]>()
            );
        }
        // SAFETY: `AlignedPage` is 4-byte aligned plain bytes of `PAGE_SIZE`;
        // `PageIndex` maps only to application pages; RAMcode is resident and IRQs are masked.
        let halfwords = unsafe { &*data.0.as_ptr().cast::<[u16; PAGE_SIZE / 2]>() };
        match unsafe {
            ramcode::program_and_verify_main_page(ramcode, page.flash_page(), halfwords)
        } {
            FlashProgramResult::Ok => true,
            FlashProgramResult::RefusedBeforeErase | FlashProgramResult::FailedAfterErase => false,
        }
    }

    #[inline(always)]
    fn button_pressed() -> bool {
        PowerButton::default().is_active()
    }

    #[inline(never)]
    fn led(on: bool) {
        // Steady dim cyan-blue (G=16, R=0, B=32) on the 10-LED WS2812 status bar + PA1 LED.
        // Never strobe the full bar (photosensitive epilepsy safety).
        const RECOVERY_GRB_HI: u32 = (16 << 24) | (32 << 8);
        StatusLed::default().set_active(on);
        // SAFETY: `PD4` is configured push-pull output and interrupts are masked throughout bootloader.
        unsafe {
            ws2812::fill_10_grb_masked::<GPIOD_BASE, 4>(if on { RECOVERY_GRB_HI } else { 0 })
        };
    }

    #[inline(always)]
    fn read_u32_le<const N: usize, const OFFSET: usize>(bytes: &[u8; N]) -> u32 {
        const {
            assert!(OFFSET + 4 <= N);
        }
        let Some((_, rest)) = bytes.split_first_chunk::<OFFSET>() else {
            unreachable!()
        };
        let Some((word, _)) = rest.split_first_chunk::<4>() else {
            unreachable!()
        };
        u32::from_le_bytes(*word)
    }

    const MAGIC_LO: u32 = u32::from_le_bytes([
        MANIFEST_MAGIC[0],
        MANIFEST_MAGIC[1],
        MANIFEST_MAGIC[2],
        MANIFEST_MAGIC[3],
    ]);
    const MAGIC_HI: u32 = u32::from_le_bytes([
        MANIFEST_MAGIC[4],
        MANIFEST_MAGIC[5],
        MANIFEST_MAGIC[6],
        MANIFEST_MAGIC[7],
    ]);

    #[repr(align(4))]
    struct AlignedPage([u8; PAGE_SIZE]);

    /// `buf[1..5]` is at offset 4, `buf[5..9]` is at offset 8, `buf[9..13]` (`rawver`)
    /// is at offset 12, and `buf[13..141]` (`data`) is at offset 16, so all header words
    /// and page data are 4-byte aligned on Cortex-M0 (eliminating `__aeabi_uread4`).
    #[repr(C, align(4))]
    struct RxFrame {
        _pad: [u8; 3],
        buf: [u8; RESPONSE_LEN],
    }

    /// Two frames in SRAM: `rx1` (at offset 0 for immediate word loads) starts all `0xff`
    /// to invalidate the manifest page and then receives body pages, while `rx0` receives
    /// and preserves the manifest page without copying.
    #[repr(C, align(4))]
    struct WorkBuf {
        rx1: RxFrame,
        rx0: RxFrame,
    }

    const WORK_WORDS: usize = core::mem::size_of::<WorkBuf>() / 4;

    const _: () = {
        assert!(core::mem::size_of::<WorkBuf>().is_multiple_of(4));
        assert!(core::mem::offset_of!(RxFrame, buf) == 3);
        assert!((core::mem::offset_of!(RxFrame, buf) + 1) == 4);
        assert!((core::mem::offset_of!(RxFrame, buf) + 5) == 8);
        assert!((core::mem::offset_of!(RxFrame, buf) + 9) == 12);
        assert!((core::mem::offset_of!(RxFrame, buf) + DATA_OFFSET) == 16);
    };

    impl RxFrame {
        #[inline(always)]
        fn read_word<const BYTE_OFF: usize>(&self) -> u32 {
            const {
                assert!(BYTE_OFF.is_multiple_of(4));
                assert!(BYTE_OFF >= 4 && BYTE_OFF + 4 <= core::mem::size_of::<Self>());
            }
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
                assert!(BYTE_OFF >= 4 && BYTE_OFF + 4 <= core::mem::size_of::<Self>());
            }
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
        fn rawver(&self) -> u32 {
            self.read_word::<12>()
        }

        #[inline(always)]
        fn data(&self) -> &AlignedPage {
            // SAFETY: `offset_of!(RxFrame, buf) + DATA_OFFSET == 16` is 4-byte aligned and
            // `DATA_OFFSET + PAGE_SIZE == 141 <= RESPONSE_LEN`.
            unsafe { &*self.buf.as_ptr().add(DATA_OFFSET).cast::<AlignedPage>() }
        }
    }

    #[inline(always)]
    fn init_work_ff(slot: &mut core::mem::MaybeUninit<WorkBuf>) -> &mut WorkBuf {
        let ptr = slot.as_mut_ptr().cast::<u32>();
        let mut i = 0usize;
        loop {
            // SAFETY: `WorkBuf` is 4-byte aligned plain-byte storage of `WORK_WORDS * 4` bytes;
            // volatile word stores initialize every byte to `0xff` without linking `__aeabi_memset*`.
            unsafe { ptr.add(i).write_volatile(u32::MAX) };
            i += 1;
            if i == WORK_WORDS {
                break;
            }
        }
        // SAFETY: every byte of `WorkBuf` has been initialized to `0xff`.
        unsafe { slot.assume_init_mut() }
    }

    /// Non-empty CRC-16/XMODEM helper returning a masked `u16` (saves the empty-slice
    /// check and caller `uxth` compared to `vesc_protocol::crc16_update`).
    #[inline(never)]
    fn crc16(mut crc: u32, bytes: &[u8]) -> u32 {
        let mut ptr = bytes.as_ptr();
        let end = ptr.wrapping_add(bytes.len());
        loop {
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

    #[inline(never)]
    fn verify_manifest(manifest: &AlignedPage, check_body: bool) -> Option<(ImageVersion, u32)> {
        let page = &manifest.0;
        let (fields, _) = page.split_first_chunk::<FIELDS_LEN>()?;
        let base = APP_BASE;
        let m0 = read_u32_le::<FIELDS_LEN, 0>(fields);
        let m1 = read_u32_le::<FIELDS_LEN, 4>(fields);
        if m0 != MAGIC_LO || m1 != MAGIC_HI || read_u32_le::<FIELDS_LEN, 8>(fields) != base {
            return None;
        }
        let size = read_u32_le::<FIELDS_LEN, 16>(fields);
        if size < MIN_APP_LEN_U32 || size > APP_BODY_SIZE_U32 {
            return None;
        }
        let entry_pc = read_u32_le::<FIELDS_LEN, 20>(fields);
        if check_body {
            // SAFETY: `base == APP_BASE` points to the contiguous `APP_BODY_SIZE` flash body.
            let body = unsafe {
                &*core::ptr::without_provenance::<[u8; APP_BODY_SIZE]>(mmio::addr_to_usize(base))
            };
            // `PVAPP004` manifest CRC-16 below covers the entire body; `lcm-shim` verifies
            // `FWB2`'s header FNV-1a on Slot B fallback, so only check header/entry bounds here.
            let w0 = read_u32_le::<APP_BODY_SIZE, 0>(body);
            let min_entry_off = if w0 == u32::from_le_bytes(*lcm_protocol::update::BL_SLOT_B_MAGIC)
            {
                if read_u32_le::<APP_BODY_SIZE, 4>(body) != entry_pc {
                    return None;
                }
                16u32
            } else {
                if w0 != m0 || read_u32_le::<APP_BODY_SIZE, 4>(body) != m1 {
                    return None;
                }
                APP_CODE_OFFSET_U32
            };
            if (entry_pc & 1) == 0 || entry_pc <= base + min_entry_off || entry_pc >= base + size {
                return None;
            }
            let calc = crc16(crc16(0, fields), body);
            let (_, tail) = page.split_first_chunk::<CRC_OFFSET>()?;
            let (crc_bytes, _) = tail.split_first_chunk::<2>()?;
            if calc != u32::from(u16::from_be_bytes(*crc_bytes)) {
                return None;
            }
        }
        ImageVersion::try_new(read_u32_le::<FIELDS_LEN, 12>(fields)).map(|v| (v, entry_pc))
    }

    #[inline(always)]
    fn verify_flash_app() -> Option<(ImageVersion, u32)> {
        // SAFETY: `APP_BASE + APP_BODY_SIZE` (`0x0800_3f80`) is 128-byte aligned flash holding the manifest page.
        let manifest = unsafe {
            &*core::ptr::without_provenance::<AlignedPage>(mmio::addr_to_usize(
                APP_BASE + APP_BODY_SIZE_U32,
            ))
        };
        verify_manifest(manifest, true)
    }

    #[repr(u32)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ExchangeOutcome {
        Exhausted = 0,
        Retry = 1,
        Verified = 2,
    }

    #[derive(Clone, Copy)]
    struct ResetFlags(u32);

    impl ResetFlags {
        const SFT: u32 = 1;
        const IWDG: u32 = 2;

        #[inline(always)]
        const fn is_iwdg(self) -> bool {
            self.0 & Self::IWDG != 0
        }

        #[inline(always)]
        const fn is_soft_reset(self) -> bool {
            (self.0 & Self::SFT) != 0 && !self.is_iwdg()
        }

        #[inline(always)]
        const fn is_cold_boot(self) -> bool {
            !self.is_iwdg() && !self.is_soft_reset()
        }
    }

    /// Consume one poll from `remaining`, blink the status LED, transmit one control frame
    /// (`page`, `version`), then either wait `CONFIRM_GAP_TICKS` (`DONE_PAGE_INDEX`) or
    /// receive & validate the 144-byte page response.
    #[inline(never)]
    fn exchange(
        uart: &Uart1Ready,
        tick: &MillisecondTick,
        frame: &mut RxFrame,
        page: u8,
        version: u32,
        remaining: &mut u32,
    ) -> ExchangeOutcome {
        let rem = *remaining;
        if rem == 0 {
            return ExchangeOutcome::Exhausted;
        }
        *remaining = rem - 1;
        // Write `version` while it is still live in `r2` to avoid a stack spill.
        frame.write_word::<12>(version);

        let w2 = HDR_W2_BASE | (u32::from(page) << 24);
        frame.buf[0] = 2;
        frame.write_word::<4>(HDR_W1_TX);
        frame.write_word::<8>(w2);
        let rx = &mut frame.buf;
        let c = crc16(0, &rx[2..13]);
        rx[13] = (c >> 8).to_le_bytes()[0];
        rx[14] = c.to_le_bytes()[0];
        rx[15] = 3;

        // Bound the RX drain so a permanently faulted RX line cannot hang bootloader.
        let mut drain = MAX_DRAIN_POLLS;
        // SAFETY: `uart` proves `USART1` is clocked and enabled; `ICR` is write-1-to-clear.
        unsafe {
            loop {
                if (mmio::read(USART1_BASE + usart1::ISR) & (usart1::ISR_ERRORS | usart1::ISR_RXNE))
                    == 0
                {
                    break;
                }
                mmio::write(USART1_BASE + usart1::ICR, usart1::ISR_ERRORS);
                let _ = mmio::read(USART1_BASE + usart1::RDR);
                drain -= 1;
                if drain == 0 {
                    break;
                }
            }
        }

        let mut timeout = TX_TIMEOUT_MS + 2;
        let mut tx = 0usize;
        while tx < REQUEST_LEN {
            if uart.try_write_byte(rx[tx]) {
                tx += 1;
            } else {
                timeout -= u32::from(tick.tick());
                if timeout == 0 {
                    return ExchangeOutcome::Exhausted;
                }
            }
        }

        let is_done = w2.cast_signed() < 0;
        let mut rx_timeout = if is_done {
            CONFIRM_GAP_TICKS
        } else {
            RX_TIMEOUT_MS
        };
        let mut used = 0usize;
        while used < RESPONSE_LEN {
            rx_timeout -= u32::from(tick.tick());
            if rx_timeout == 0 {
                return ExchangeOutcome::Retry;
            }
            if !is_done {
                match uart.poll_rx() {
                    RxPoll::Empty => (),
                    RxPoll::Error => used = 0,
                    RxPoll::Byte(byte) => {
                        rx[used] = byte;
                        if used != 0 || byte == 2 {
                            used += 1;
                        }
                    }
                }
            }
        }
        // `frame.buf[0]` is already guaranteed `== 2` whenever `used == RESPONSE_LEN`.
        if frame.read_word::<4>() == HDR_W1_TX + HDR_W1_RX_DELTA
            && frame.read_word::<8>() == w2
            && frame.buf[RESPONSE_LEN - 1] == 3
            && crc16(0, &frame.buf[2..143]) == 0
        {
            ExchangeOutcome::Verified
        } else {
            ExchangeOutcome::Retry
        }
    }

    /// Wait up to `limit` ms while active-low `PC3` button reads `want_high_bit`
    /// (`0` = pressed, `1 << 3` = released). When waiting on a press (`0`),
    /// tolerate up to `DEBOUNCE_MS` consecutive opposite samples so mechanical
    /// switch bounce cannot abort a 4 s recovery hold or release wait.
    #[inline(never)]
    fn wait_button(tick: &MillisecondTick, want_high_bit: u32, limit: u32) -> u32 {
        const BUTTON_BIT: u32 = Pin::<GPIOC_BASE, 3>::new().bit();
        const DEBOUNCE_MS: u32 = 50;
        let miss_limit = if want_high_bit == 0 { DEBOUNCE_MS } else { 1 };
        let mut elapsed = 0u32;
        let mut miss = 0u32;
        while elapsed < limit {
            // SAFETY: `GPIOC_IDR` is a readable GPIO input register initialized before entry.
            if (unsafe { mmio::read(GPIOC_BASE + hk32f030m::regs::GPIO_IDR) } & BUTTON_BIT)
                == want_high_bit
            {
                miss = 0;
                elapsed += 1;
            } else {
                miss += 1;
                if miss >= miss_limit {
                    break;
                }
            }
            while !tick.tick() {}
        }
        elapsed
    }

    #[inline(always)]
    fn maintenance(
        ramcode: &RamcodeReady,
        uart: &Uart1Ready,
        tick: &MillisecondTick,
        reset_flags: ResetFlags,
    ) -> Option<u32> {
        let mut remaining = if reset_flags.is_iwdg() || reset_flags.is_soft_reset() {
            RECOVERY_POLLS
        } else {
            0
        };
        if wait_button(tick, 0, HOLD_MS) == HOLD_MS {
            led(true);
            let _ = wait_button(tick, 0, RELEASE_WAIT_MS);
            remaining = MAINTENANCE_POLLS;
        }
        let initial = verify_flash_app();
        // Only refuse to boot (and power off on recovery timeout) when flash holds NO valid app.
        // On an IWDG reset with a valid app, offer a brief recovery window so an armed bridge can
        // recover a crash-looping app, then boot the valid app instead of dropping PA2.
        let mut boot_entry = initial.map(|(_, entry)| entry);
        const {
            assert!(APP_WRITABLE_MASK == !0x0f);
        }
        if (!flash::wrpr()) >> 4 == 0 {
            if boot_entry.is_none() {
                remaining = MAINTENANCE_POLLS;
            }
            if remaining != 0 {
                led(true);
            }
            let mut storage = core::mem::MaybeUninit::<WorkBuf>::uninit();
            let work = init_work_ff(&mut storage);
            let mut ver = initial.map_or(0, |(v, _)| v.get());

            // Phase 1: wait for a valid manifest page from the bridge.
            loop {
                match exchange(
                    uart,
                    tick,
                    &mut work.rx0,
                    MANIFEST_PAGE_INDEX,
                    ver,
                    &mut remaining,
                ) {
                    ExchangeOutcome::Exhausted => return boot_entry,
                    ExchangeOutcome::Retry => {}
                    ExchangeOutcome::Verified => {
                        if verify_manifest(work.rx0.data(), false).is_some() {
                            break;
                        }
                    }
                }
            }

            // Phase 2: invalidate flash manifest page BEFORE programming body page 0.
            // `work.rx1.data()` is still all `0xff`; `work.rx0` keeps the manifest without copying.
            if !replace_page(ramcode, PageIndex::MANIFEST, work.rx1.data()) {
                return None;
            }
            ver = work.rx0.rawver();
            remaining = MAINTENANCE_POLLS;
            let mut page = 0u32;
            while page < u32::from(MANIFEST_PAGE_INDEX) {
                let page_u8 = page.to_le_bytes()[0];
                match exchange(uart, tick, &mut work.rx1, page_u8, ver, &mut remaining) {
                    ExchangeOutcome::Exhausted => return None,
                    ExchangeOutcome::Retry => {}
                    ExchangeOutcome::Verified => {
                        if work.rx1.rawver() == ver {
                            let Some(idx) = PageIndex::try_new(page_u8) else {
                                return None;
                            };
                            if !replace_page(ramcode, idx, work.rx1.data()) {
                                return None;
                            }
                            page += 1;
                        }
                    }
                }
            }

            // Verify full body CRC-16 and entry address BEFORE committing manifest page.
            let manifest = work.rx0.data();
            let Some((installed, entry_pc)) = verify_manifest(manifest, true) else {
                return None;
            };
            if !replace_page(ramcode, PageIndex::MANIFEST, manifest) {
                return None;
            }
            boot_entry = Some(entry_pc);

            // Phase 3: transmit 3x CONFIRM frames spaced by >= 10 ms.
            remaining = CONFIRM_COUNT;
            while exchange(
                uart,
                tick,
                &mut work.rx1,
                DONE_PAGE_INDEX,
                installed.get(),
                &mut remaining,
            ) != ExchangeOutcome::Exhausted
            {}
            return boot_entry;
        }
        boot_entry
    }

    #[inline(always)]
    fn power_off() -> ! {
        // Clear status bar + PA1 LED before dropping power latch;
        // PA2 (power latch) + PA3 (buzzer) LOW; PC6/PC7 (headlights) LOW;
        // PC5 remains a floating input on every board.
        led(false);
        gpio::reset_pins::<GPIOA_BASE, 0x000c>();
        gpio::reset_pins::<GPIOC_BASE, GPIOC_RESET_MASK>();
        // If an external rail keeps VDD up after PA2 drops, allow a fresh button press to reboot.
        let mut released = false;
        loop {
            Watchdog::pet();
            if !button_pressed() {
                released = true;
            } else if released {
                system::sys_reset();
            }
        }
    }

    const SYST_CSR: u32 = 0xe000_e010;
    const SYST_RVR: u32 = 0xe000_e014;
    const SYST_CVR: u32 = 0xe000_e018;
    const SYST_RELOAD_1KHZ: u32 = SysTickReload::from_hz(32_000_000, 1_000).raw();
    const USART1_BRR_115200: u32 = BaudDivider::from_pclk(32_000_000, 115_200).raw();

    #[inline(always)]
    fn lock_ports() -> bool {
        let locked_val = GPIO_LCKR_LOCK_KEY | GPIO_LCKR_ALL_PINS;
        let mut lckr = GPIOA_BASE + GPIO_LCKR;
        let mut idx = 0u32;
        while idx < 4 {
            // SAFETY: HK32F030M vendor `GPIO_PinLockConfig` sequence
            // (LCKK=1, LCKK=0, LCKK=1, 2 reads; bits 7:0 only per UM §8.3.8).
            // All four GPIO clocks were enabled by `RCC_OPS`.
            let r2 = unsafe {
                mmio::write(lckr, locked_val);
                mmio::write(lckr, GPIO_LCKR_ALL_PINS);
                mmio::write(lckr, locked_val);
                let _ = mmio::read(lckr);
                mmio::read(lckr)
            };
            if idx < 2 && (r2 & locked_val) != locked_val {
                return false;
            }
            lckr += 0x0400;
            idx += 1;
        }
        true
    }

    #[inline(always)]
    fn bootloader_main() -> ! {
        system::disable_interrupts();
        // SAFETY: bootloader cold/warm reset entry owns RCC, FLASH_ACR, SysTick, USART1, and GPIO
        // before any GPIO lock; performs the exact 32 MHz HSI + 2 WS + factory trim + /8 flash
        // clock + GPIOA..D + USART1 115200 8N1 + 1 ms SysTick init sequence.
        let (reset_flags, periph) = unsafe {
            let csr = mmio::read(RCC_BASE + rcc::CSR);
            mmio::write(RCC_BASE + rcc::CSR, csr | rcc::CSR_RMVF);
            let reset_flags = ResetFlags((csr >> 28) & 7);

            let flash_acr = FLASH_CTRL_BASE + flash_regs::ACR;
            mmio::write(
                flash_acr,
                (mmio::read(flash_acr) & !flash_regs::FLASH_ACR_LATENCY_MASK)
                    | flash_regs::FLASH_ACR_LATENCY_2WS,
            );
            let trim = mmio::read(HSI_TRIM_ADDR);
            let mut cr = mmio::read(RCC_BASE + rcc::CR) | rcc::CR_HSION;
            let trimmed = (trim << rcc::CR_HSITRIM_SHIFT) & rcc::CR_HSITRIM_MASK;
            if trimmed != 0 && (trim & (trim >> 16)) == 0 {
                cr = (cr & !rcc::CR_HSITRIM_MASK) | trimmed;
            }
            mmio::write(RCC_BASE + rcc::CR, cr);
            let mut wait = CLOCK_WAIT_LIMIT;
            while mmio::read(RCC_BASE + rcc::CR) & rcc::CR_HSIRDY == 0 {
                if wait == 0 {
                    system::sys_reset();
                }
                wait -= 1;
            }
            apply_reg_ops(RCC_OPS_START, RCC_BASE);
            wait = CLOCK_WAIT_LIMIT;
            while mmio::read(RCC_BASE + rcc::CFGR) & rcc::CFGR_SWS_MASK != rcc::CFGR_SWS_HSI {
                if wait == 0 {
                    system::sys_reset();
                }
                wait -= 1;
            }
            mmio::write(SYST_RVR, SYST_RELOAD_1KHZ);
            mmio::write(SYST_CVR, 0);
            mmio::write(SYST_CSR, 5);
            mmio::write(USART1_BASE + usart1::BRR, USART1_BRR_115200);
            mmio::write(USART1_BASE + usart1::CR1, usart1::CR1_ENABLE_TX_RX);

            (reset_flags, BootPeripherals::from_bootloader())
        };
        gpio::reset_pins::<GPIOC_BASE, GPIOC_RESET_MASK>();
        // SAFETY: `PRE_GPIO_START` holds compile-time SWD-checked `PORT_C` ops.
        unsafe { apply_reg_ops(PRE_GPIO_START, GPIOA_BASE) };

        if reset_flags.is_cold_boot() {
            // Wake immediately on button press (preserving the 4 s recovery hold check),
            // or latch PA2 unconditionally after a 500 ms settle window for BMS/charger wakes.
            let _ = wait_button(
                &periph.tick,
                Pin::<GPIOC_BASE, 3>::new().bit(),
                COLD_BOOT_WAIT_MS,
            );
        }

        gpio::reset_pins::<GPIOA_BASE, 0x0008>();
        gpio::set_pins::<GPIOA_BASE, 0x0006>();
        gpio::reset_pins::<GPIOD_BASE, { 1 << 4 }>();
        // SAFETY: `POST_GPIO_START` holds compile-time SWD-checked `PORT_A/B/D` ops.
        unsafe { apply_reg_ops(POST_GPIO_START, GPIOA_BASE) };

        // SAFETY: linker reserves disjoint ROM/SRAM ramcode regions.
        let ramcode = unsafe { flash::copy_ramcode() };
        if let Some(entry_pc) = maintenance(&ramcode, &periph.uart1, &periph.tick, reset_flags)
            && lock_ports()
        {
            // SAFETY: arm software IWDG (~3.0 s: Div256 + 1335) before booting app;
            // follows RM §§16.2.1/16.3.4 (start -> unlock -> PR/RLR -> wait SR -> reload).
            unsafe {
                const {
                    assert!(IWDG_KEY_UNLOCK == IWDG_KEY_RELOAD >> 1);
                }
                let reload = IWDG_KEY_RELOAD;
                mmio::write(IWDG_KR, IWDG_KEY_START);
                mmio::write(IWDG_KR, reload >> 1);
                mmio::write(IWDG_BASE + iwdg::PR, IwdgPrescaler::Div256.raw());
                mmio::write(IWDG_BASE + iwdg::RLR, IWDG_RELOAD_3S.raw());
                while mmio::read(IWDG_SR_ADDR) & (iwdg::SR_PVU | iwdg::SR_RVU) != 0 {}
                mmio::write(IWDG_KR, reload);
                // verify_flash_app validated `entry_pc`; GPIO is locked and IRQs remain disabled.
                system::jump_with_msp(hk32f030m::INITIAL_MSP, entry_pc)
            }
        }
        power_off();
    }
}
