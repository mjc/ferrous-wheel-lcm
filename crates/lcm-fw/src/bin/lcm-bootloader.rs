//! Single-slot recovery bootloader for HK32F030M.
#![deny(unsafe_code)]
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
        clock::{self, BootPeripherals},
        flash::{self, FlashPage, FlashProgramResult, RamcodeReady},
        gpio,
        iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
        mmio, system,
        time::MillisecondTick,
        usart::{RxPoll, Uart1Ready},
    };
    use hk32f030m::regs::{
        AlternateFunction, BaudDivider, GPIO_AFRL, GPIO_LCKR, GPIO_LCKR_ALL_PINS,
        GPIO_LCKR_LOCK_KEY, GPIO_MODER, GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR, GPIOA_BASE,
        GPIOB_BASE, GPIOC_BASE, GPIOD_BASE, GpioPort, OutputSpeed, OutputType, Pin, PinMode,
        PortConfig, Pull, RCC_BASE, RegisterUpdate, SysTickReload, USART1_BASE, is_swd_safe_1bit,
        is_swd_safe_2bit, is_swd_safe_afrl, rcc, usart1,
    };
    use lcm_fw::board::{StatusLed, TX_TIMEOUT_MS, status_bar, wait_for_wake};
    use lcm_fw::signal::ActiveOutput;
    use lcm_protocol::update::{
        APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_CODE_OFFSET, APP_WRITABLE_MASK,
        BL_SLOT_A_MAGIC, BL_VERSION_CURRENT, BOOTLOADER_PAGES_U8, BOOTLOADER_WRPR_MASK, BodyPage,
        DONE_PAGE_INDEX, FRAME_PREFIX, ImageVersion, MANIFEST_MAGIC, MANIFEST_PAGE_INDEX,
        MIN_APP_LEN, PageIndex, REQUEST_LEN, RESPONSE_LEN,
    };
    use vesc_leds::Grb;

    const MAINTENANCE_POLLS: u32 = 600;
    const RECOVERY_POLLS: u32 = 20;
    const COLD_BOOT_WAIT_MS: u32 = 500;
    const RELEASE_DEBOUNCE_MS: u32 = 50;
    const HOLD_MS: u32 = 4_000;
    const RELEASE_WAIT_MS: u32 = 10 << 10;
    const CLOCK_WAIT_LIMIT: u32 = 1 << 16;
    const RX_TIMEOUT_MS: u32 = 150;
    const MAX_DRAIN_POLLS: core::num::NonZeroU32 = nonzero_u32(64);
    const CONFIRM_COUNT: u32 = 3;
    // 12 ticks without pre-clearing SysTick COUNTFLAG guarantees >= 10 ms between confirmations.
    const CONFIRM_GAP_TICKS: u32 = 12;
    const FIELDS_LEN: usize = 24;
    const CRC_OFFSET: usize = PAGE_SIZE - 2;
    const DATA_OFFSET: usize = 13;
    const APP_CODE_OFFSET_U32: u32 = 8;
    const APP_ENTRY_PC: u32 = APP_BASE + APP_CODE_OFFSET_U32 + 1;
    const MIN_APP_LEN_U32: u32 = APP_CODE_OFFSET_U32 + 2;

    #[expect(
        clippy::panic,
        reason = "non-zero frequency constants are compile-time checked"
    )]
    const fn nonzero_u32(value: u32) -> core::num::NonZeroU32 {
        match core::num::NonZeroU32::new(value) {
            Some(value) => value,
            None => panic!("frequency and poll-budget constants must be nonzero"),
        }
    }
    const IWDG_RELOAD_3S: IwdgReload = IwdgReload::new(1335);
    const AF1: AlternateFunction = AlternateFunction::Af1;
    const AF3: AlternateFunction = AlternateFunction::Af3;
    // Yes, this is code golf: Slot A is only 1,792 bytes, so the spots marked
    // "code golf" below trade readability for flash. It is intentional.
    //
    // Code golf: the fixed header bytes are prebuilt as words so that one store
    // (TX) or one compare (RX) replaces a byte-by-byte loop.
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

    // Code golf: register setup is a byte-packed table run by one small
    // interpreter (`apply_ops`) instead of separate read-modify-write code for
    // each register. The `const fn` builders check every entry at compile time.
    /// Packed 3-byte GPIO read-modify-write operation `[meta, clear_byte, set_byte]`:
    /// - `meta[7:6]`: port index (`0=A, 1=B, 2=C, 3=D`) -> `GPIOA_BASE | ((meta & 0xc0) << 4)`
    /// - `meta[5:2]`: register offset (`0x00..=0x3c`, aligned to 4) -> `meta & 0x3c`
    /// - `meta[1:0]`: byte lane (`0..=3`) -> `shift = (meta & 3) << 3`
    const fn gpio_rmw_op(port_idx: u8, reg_off: u32, lane: u8, update: RegisterUpdate) -> [u8; 3] {
        #[expect(clippy::panic, reason = "compile-time const table builder check")]
        let port = match port_idx {
            0 => GpioPort::A,
            1 => GpioPort::B,
            2 => GpioPort::C,
            3 => GpioPort::D,
            _ => panic!("invalid port index"),
        };
        assert!(reg_off <= 0x3c && reg_off.is_multiple_of(4));
        assert!(lane < 4);
        let clear_bytes = update.clear().to_le_bytes();
        let set_bytes = update.set().to_le_bytes();
        #[expect(clippy::panic, reason = "compile-time const table builder check")]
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
        let lane_update = RegisterUpdate::new(clear32, set32);
        #[expect(clippy::panic, reason = "compile-time const table builder check")]
        match reg_off {
            GPIO_MODER | GPIO_OSPEEDR | GPIO_PUPDR => {
                assert!(is_swd_safe_2bit(port, lane_update))
            }
            GPIO_OTYPER => assert!(is_swd_safe_1bit(port, lane_update)),
            GPIO_AFRL => assert!(is_swd_safe_afrl(port, lane_update)),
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
        #[expect(clippy::panic, reason = "compile-time const table builder check")]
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

    #[repr(usize)]
    #[derive(Clone, Copy)]
    enum RegOpSection {
        Rcc = RCC_OPS_START,
        PreGpio = PRE_GPIO_START,
        PostGpio = POST_GPIO_START,
    }

    impl RegOpSection {
        const fn start(self) -> usize {
            match self {
                Self::Rcc => RCC_OPS_START,
                Self::PreGpio => PRE_GPIO_START,
                Self::PostGpio => POST_GPIO_START,
            }
        }
    }

    /// Derive both address parameters from the section at each call site.
    /// Only GPIO metadata encodes a port index (bits 7:6 become bits 11:10).
    #[inline(always)]
    #[expect(
        unsafe_code,
        reason = "caller owns the selected RCC or GPIO peripherals"
    )]
    unsafe fn apply_reg_ops(section: RegOpSection) {
        let (base, hi_shift) = match section {
            RegOpSection::Rcc => (RCC_BASE, 0),
            RegOpSection::PreGpio | RegOpSection::PostGpio => (GPIOA_BASE, 4),
        };
        // SAFETY: The caller owns the selected peripherals. The match above
        // pairs each section with its validated address encoding.
        unsafe { apply_ops(section, base, hi_shift) }
    }

    /// Apply sentinel-terminated packed byte-lane RMW operations starting at `REG_OPS[section]`.
    /// Passing `section` first also avoids false matches in the static Thumb-1 auditor.
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "applies compile-time checked RCC/GPIO RMW tables"
    )]
    #[inline(never)]
    unsafe fn apply_ops(section: RegOpSection, base: u32, hi_shift: u32) {
        // SAFETY: `RegOpSection` only names `RCC_OPS_START`, `PRE_GPIO_START`, or `POST_GPIO_START`,
        // each terminated by `REG_OPS_END` within `REG_OPS` and verified at compile time.
        unsafe {
            let mut ptr = REG_OPS.as_ptr().add(section.start());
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
    fn replace_page(ramcode: &RamcodeReady, page: PageIndex, data: &FlashPage) -> bool {
        #[expect(unsafe_code, reason = "invoke .ramcode page writer with IRQs disabled")]
        // SAFETY: `PageIndex` maps only to application pages; RAMcode is resident
        // and interrupts remain masked throughout the bootloader.
        match unsafe {
            ramcode::program_and_verify_main_page(ramcode, page.flash_page(), data.as_halfwords())
        } {
            FlashProgramResult::Ok => true,
            FlashProgramResult::RefusedBeforeErase | FlashProgramResult::FailedAfterErase => false,
        }
    }

    #[inline(never)]
    fn led(on: bool) {
        // Steady dim cyan-blue (G=16, R=0, B=32) on the 10-LED WS2812 status bar + PA1 LED.
        // Never strobe the full bar (photosensitive epilepsy safety).
        const RECOVERY: Grb = Grb::new(0, 16, 32);
        StatusLed::default().set_active(on);
        #[expect(unsafe_code, reason = "interrupts remain masked from bootloader reset")]
        // SAFETY: interrupts stay masked from reset through the entire bootloader.
        let cs = unsafe { hk32f030m::cortex_m::interrupt::CriticalSection::new() };
        status_bar().fill_grb_masked::<10>(if on { RECOVERY } else { Grb::OFF }, cs);
    }

    #[inline(always)]
    fn read_u32_le<const N: usize, const OFFSET: usize>(bytes: &[u8; N]) -> u32 {
        const {
            assert!(OFFSET + 4 <= N);
        }
        #[expect(
            clippy::unreachable,
            reason = "const assert guarantees OFFSET + 4 <= N"
        )]
        let Some((_, rest)) = bytes.split_first_chunk::<OFFSET>() else {
            unreachable!()
        };
        #[expect(
            clippy::unreachable,
            reason = "const assert guarantees OFFSET + 4 <= N"
        )]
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

    // Code golf: the padding exists only so header words and page data can be
    // accessed as aligned words through the raw helpers below.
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
                assert!(
                    BYTE_OFF >= 4
                        && BYTE_OFF + 4 <= core::mem::offset_of!(Self, buf) + RESPONSE_LEN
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
                    BYTE_OFF >= 4
                        && BYTE_OFF + 4 <= core::mem::offset_of!(Self, buf) + RESPONSE_LEN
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
        fn rawver(&self) -> u32 {
            self.read_word::<12>()
        }

        #[inline(always)]
        fn data(&self) -> &FlashPage {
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

    // Code golf: a volatile word loop keeps `__aeabi_memset` out of the image.
    #[inline(always)]
    fn init_work_ff(slot: &mut core::mem::MaybeUninit<WorkBuf>) -> &mut WorkBuf {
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

    // Code golf: the unsafe non-empty precondition skips the empty-slice check
    // and caller `uxth` compared to `vesc_protocol::crc16_update`.
    /// CRC-16/XMODEM helper returning a masked `u16`.
    ///
    /// # Safety
    ///
    /// `bytes` must not be empty.
    #[inline(never)]
    #[expect(unsafe_code, reason = "the helper requires non-empty input")]
    unsafe fn crc16(mut crc: u32, bytes: &[u8]) -> u32 {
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

    /// A header can start a transfer. Only a verified body can supply a jump address.
    mod manifest {
        use super::{
            APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_CODE_OFFSET_U32, CRC_OFFSET,
            FIELDS_LEN, FlashPage, ImageVersion, MAGIC_HI, MAGIC_LO, MIN_APP_LEN_U32, crc16, flash,
            read_u32_le,
        };

        struct ParsedManifest {
            version: ImageVersion,
            entry: u32,
        }

        #[derive(Clone, Copy)]
        pub(super) struct VerifiedEntry(u32);

        impl VerifiedEntry {
            pub(super) fn address(self) -> u32 {
                self.0
            }
        }

        pub(super) struct BootableApp {
            pub(super) version: ImageVersion,
            pub(super) entry: VerifiedEntry,
        }

        enum Check {
            Header,
            Full,
        }

        pub(super) enum UpdateTarget {
            App,
            Bootloader,
        }

        pub(super) fn target(manifest: &FlashPage) -> Option<UpdateTarget> {
            // lcm-app.ld fixes Reset at APP_BASE + 8. The updater starts with
            // a 128-byte .bl_header, so its entry differs from the app's.
            let parsed = verify_manifest(manifest, Check::Header)?;
            Some(if parsed.entry == super::APP_ENTRY_PC {
                UpdateTarget::App
            } else {
                UpdateTarget::Bootloader
            })
        }

        #[inline(never)]
        fn verify_manifest(manifest: &FlashPage, check: Check) -> Option<ParsedManifest> {
            let page = &manifest.bytes;
            let (fields, _) = page.split_first_chunk::<FIELDS_LEN>()?;
            let base = APP_BASE;
            let m0 = read_u32_le::<FIELDS_LEN, 0>(fields);
            let m1 = read_u32_le::<FIELDS_LEN, 4>(fields);
            if m0 != MAGIC_LO || m1 != MAGIC_HI || read_u32_le::<FIELDS_LEN, 8>(fields) != base {
                return None;
            }
            let size = read_u32_le::<FIELDS_LEN, 16>(fields);
            if !(MIN_APP_LEN_U32..=APP_BODY_SIZE_U32).contains(&size) {
                return None;
            }
            let entry_pc = read_u32_le::<FIELDS_LEN, 20>(fields);
            if matches!(check, Check::Full) {
                let body = flash::main_flash::<APP_BASE, APP_BODY_SIZE>();
                // `PVAPP004` manifest CRC-16 below covers the entire body; `lcm-shim` verifies
                // `FWB2`'s header FNV-1a on Slot B fallback, so only check header/entry bounds here.
                let w0 = read_u32_le::<APP_BODY_SIZE, 0>(body);
                let min_entry_off =
                    if w0 == u32::from_le_bytes(*lcm_protocol::update::BL_SLOT_B_MAGIC) {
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
                if (entry_pc & 1) == 0
                    || entry_pc <= base + min_entry_off
                    || entry_pc >= base + size
                {
                    return None;
                }
                #[expect(unsafe_code, reason = "fixed nonempty header and body")]
                // SAFETY: both slices have fixed, nonzero lengths.
                let calc = unsafe { crc16(crc16(0, fields), body) };
                let (_, tail) = page.split_first_chunk::<CRC_OFFSET>()?;
                let (crc_bytes, _) = tail.split_first_chunk::<2>()?;
                if calc != u32::from(u16::from_be_bytes(*crc_bytes)) {
                    return None;
                }
            }
            ImageVersion::try_new(read_u32_le::<FIELDS_LEN, 12>(fields)).map(|version| {
                ParsedManifest {
                    version,
                    entry: entry_pc,
                }
            })
        }

        pub(super) fn verify(manifest: &FlashPage) -> Option<BootableApp> {
            let parsed = verify_manifest(manifest, Check::Full)?;
            Some(BootableApp {
                version: parsed.version,
                entry: VerifiedEntry(parsed.entry),
            })
        }

        pub(super) fn installed() -> Option<BootableApp> {
            verify(flash::main_flash_page::<{ APP_BASE + APP_BODY_SIZE_U32 }>())
        }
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
        const fn is_cold_boot(self) -> bool {
            self.0 & (Self::IWDG | Self::SFT) == 0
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
        let Some(rem) = remaining.checked_sub(1) else {
            return ExchangeOutcome::Exhausted;
        };
        *remaining = rem;
        // Write `version` while it is still live in `r2` to avoid a stack spill.
        frame.write_word::<12>(version);

        let w2 = HDR_W2_BASE | (u32::from(page) << 24);
        frame.buf[0] = 2;
        frame.write_word::<4>(HDR_W1_TX);
        frame.write_word::<8>(w2);
        let rx = &mut frame.buf;
        #[expect(unsafe_code, reason = "frame header CRC slice is non-empty")]
        // SAFETY: the fixed header range contains 11 bytes.
        let c = unsafe { crc16(0, &rx[2..13]) };
        rx[13] = (c >> 8).to_le_bytes()[0];
        rx[14] = c.to_le_bytes()[0];
        rx[15] = 3;

        // Bound the RX drain so a permanently faulted RX line cannot hang bootloader.
        uart.drain_rx(MAX_DRAIN_POLLS);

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

        // Code golf: `page` is the top byte of `w2`, so the sign bit is set only for
        // `DONE_PAGE_INDEX` (0xff); real page indexes are below 128. The receive loop
        // below also serves as the post-confirm delay: when done it only counts down.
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
            && {
                #[expect(unsafe_code, reason = "fixed response CRC slice is non-empty")]
                // SAFETY: the fixed response range contains 141 bytes.
                unsafe {
                    crc16(0, &frame.buf[2..143]) == 0
                }
            }
        {
            ExchangeOutcome::Verified
        } else {
            ExchangeOutcome::Retry
        }
    }

    /// Count matching samples up to the limit. A sustained opposite level
    /// ends the wait early (50 released samples during recovery, one at cold boot).
    #[inline(never)]
    fn wait_button(
        tick: &MillisecondTick,
        want_high_bit: u32,
        mut left: u32,
        tolerance: u32,
    ) -> bool {
        const BUTTON_BIT: u32 = Pin::<GPIOC_BASE, 3>::new().bit();
        let mut miss = tolerance;
        loop {
            if (gpio::read_idr::<GPIOC_BASE>() ^ want_high_bit) & BUTTON_BIT == 0 {
                miss = tolerance;
                left -= 1;
            } else {
                miss -= 1;
                if miss == 0 {
                    return false;
                }
            }
            while !tick.tick() {}
            if left == 0 {
                return true;
            }
        }
    }

    #[inline(always)]
    fn maintenance(
        uart: &Uart1Ready,
        tick: &MillisecondTick,
        reset_flags: ResetFlags,
    ) -> Option<manifest::VerifiedEntry> {
        let mut poll_budget = if !reset_flags.is_cold_boot() {
            RECOVERY_POLLS
        } else {
            0
        };
        if wait_button(tick, 0, HOLD_MS, RELEASE_DEBOUNCE_MS) {
            led(true);
            let _ = wait_button(tick, 0, RELEASE_WAIT_MS, RELEASE_DEBOUNCE_MS);
            poll_budget = MAINTENANCE_POLLS;
        }
        let installed = manifest::installed();
        let initial = installed.as_ref().map(|app| app.entry);
        // Only refuse to boot (and power off on recovery timeout) when flash holds NO valid app.
        // On an IWDG reset with a valid app, offer a brief recovery window so an armed bridge can
        // recover a crash-looping app, then boot the valid app instead of dropping PA2.
        const {
            assert!(APP_WRITABLE_MASK == !0x0f);
        }
        if (!flash::wrpr()) >> 4 != 0 {
            return initial;
        }
        if initial.is_none() {
            poll_budget = MAINTENANCE_POLLS;
        } else if poll_budget == 0 {
            return initial;
        }
        led(true);
        // Only maintenance polls can need the flash writer.
        #[expect(unsafe_code, reason = "copy .ramcode once into reserved SRAM")]
        // SAFETY: this is the sole copy during reset, before any flash write.
        // IRQs are masked and the linker reserves the low 256 bytes of SRAM
        // separately from the stack. The source lies in readable main flash.
        let ramcode = unsafe { flash::copy_ramcode() };

        let mut storage = core::mem::MaybeUninit::<WorkBuf>::uninit();
        let work = init_work_ff(&mut storage);
        let current_version = installed.map_or(0, |app| app.version.get());

        // A timeout can still boot the installed app until its manifest is erased.
        let mut remaining = poll_budget;
        loop {
            match exchange(
                uart,
                tick,
                &mut work.rx0,
                MANIFEST_PAGE_INDEX,
                current_version,
                &mut remaining,
            ) {
                ExchangeOutcome::Exhausted => return initial,
                ExchangeOutcome::Verified => match manifest::target(work.rx0.data()) {
                    None => continue,
                    Some(manifest::UpdateTarget::Bootloader)
                        if flash::wrpr() & BOOTLOADER_WRPR_MASK != BOOTLOADER_WRPR_MASK =>
                    {
                        // Keep the working app when Slot A cannot be updated.
                        return initial;
                    }
                    Some(_) => break,
                },
                ExchangeOutcome::Retry => {}
            }
        }

        // Phase 2: invalidate flash manifest page BEFORE programming body page 0.
        // `work.rx1.data()` is still all `0xff`; `work.rx0` keeps the manifest without copying.
        if !replace_page(&ramcode, PageIndex::MANIFEST, work.rx1.data()) {
            return None;
        }
        let transfer_version = work.rx0.rawver();
        remaining = MAINTENANCE_POLLS;
        let mut page = BodyPage::FIRST;
        loop {
            match exchange(
                uart,
                tick,
                &mut work.rx1,
                page.as_u8(),
                transfer_version,
                &mut remaining,
            ) {
                ExchangeOutcome::Exhausted => return None,
                ExchangeOutcome::Retry => continue,
                ExchangeOutcome::Verified if work.rx1.rawver() != transfer_version => continue,
                ExchangeOutcome::Verified => {}
            }
            if !replace_page(&ramcode, page.as_page_index(), work.rx1.data()) {
                return None;
            }
            let Some(next) = page.next() else { break };
            page = next;
        }

        // Verify full body CRC-16 and entry address BEFORE committing manifest page.
        let header = work.rx0.data();
        let installed = manifest::verify(header)?;
        if !replace_page(&ramcode, PageIndex::MANIFEST, header) {
            return None;
        }

        // Phase 3: transmit 3x CONFIRM frames spaced by >= 10 ms.
        remaining = CONFIRM_COUNT;
        while exchange(
            uart,
            tick,
            &mut work.rx1,
            DONE_PAGE_INDEX,
            installed.version.get(),
            &mut remaining,
        ) != ExchangeOutcome::Exhausted
        {}
        Some(installed.entry)
    }

    #[inline(always)]
    fn power_off(tick: &MillisecondTick) -> ! {
        // Clear status bar + PA1 LED before dropping power latch;
        // PA2 (power latch) + PA3 (buzzer) LOW; PC6/PC7 (headlights) LOW;
        // PC5 remains a floating input on every board.
        led(false);
        gpio::reset_pins::<GPIOA_BASE, 0x000c>();
        gpio::reset_pins::<GPIOC_BASE, GPIOC_RESET_MASK>();
        wait_for_wake(tick)
    }

    const SYST_CSR: u32 = 0xe000_e010;
    const SYST_RVR: u32 = 0xe000_e014;
    const SYST_CVR: u32 = 0xe000_e018;
    const SYST_RELOAD_1KHZ: u32 = SysTickReload::from_hz(32_000_000, nonzero_u32(1_000)).raw();
    const USART1_BRR_115200: u32 = BaudDivider::from_pclk(32_000_000, nonzero_u32(115_200)).raw();

    #[inline(always)]
    fn lock_ports() -> bool {
        let locked_val = GPIO_LCKR_LOCK_KEY | GPIO_LCKR_ALL_PINS;
        let mut port = GPIOA_BASE;
        while port <= GPIOD_BASE {
            let lckr = port + GPIO_LCKR;
            #[expect(
                unsafe_code,
                clippy::multiple_unsafe_ops_per_block,
                reason = "GPIOx_LCKR lock sequence on ports A..D"
            )]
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
            // Only require confirmation on ports A and B; HK32F030M's vendor driver
            // (`GPIO_PinLockConfig`) does not guarantee `GPIOx_LCKR` lock readback on C/D.
            if port < GPIOC_BASE && (r2 & locked_val) != locked_val {
                return false;
            }
            port += GPIOB_BASE - GPIOA_BASE;
        }
        true
    }

    #[inline(always)]
    fn bootloader_main() -> ! {
        system::disable_interrupts();
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "reset-entry RCC_CSR read and clear"
        )]
        // SAFETY: reset entry owns `RCC_CSR` and reads/clears reset cause flags once.
        let reset_flags = unsafe {
            let csr = mmio::read(RCC_BASE + rcc::CSR);
            mmio::write(RCC_BASE + rcc::CSR, csr | rcc::CSR_RMVF);
            ResetFlags((csr >> 28) & 7)
        };
        #[expect(unsafe_code, reason = "reset-entry 32 MHz HSI and 2 WS flash init")]
        // SAFETY: interrupts are masked at reset entry before flash/clock dividers depend on HSI.
        unsafe {
            clock::init_hsi_32mhz(CLOCK_WAIT_LIMIT)
        };
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "apply verified RCC divider and clock-gate table"
        )]
        // SAFETY: `RegOpSection::Rcc` configures clock dividers and enables GPIO/USART1 clocks.
        unsafe {
            apply_reg_ops(RegOpSection::Rcc);
            let mut wait = CLOCK_WAIT_LIMIT;
            while mmio::read(RCC_BASE + rcc::CFGR) & rcc::CFGR_SWS_MASK != rcc::CFGR_SWS_HSI {
                if wait == 0 {
                    system::sys_reset();
                }
                wait -= 1;
            }
        }
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "initialize SysTick and USART1 before claiming handles"
        )]
        // SAFETY: `SysTick` and `USART1` are clocked by `RegOpSection::Rcc`; initialize
        // 1 ms tick and 115200 8N1 polling before claiming `BootPeripherals`.
        let periph = unsafe {
            mmio::write(SYST_RVR, SYST_RELOAD_1KHZ);
            mmio::write(SYST_CVR, 0);
            mmio::write(SYST_CSR, 5);
            mmio::write(USART1_BASE + usart1::BRR, USART1_BRR_115200);
            mmio::write(USART1_BASE + usart1::CR1, usart1::CR1_ENABLE_TX_RX);
            BootPeripherals::from_bootloader()
        };
        gpio::reset_pins::<GPIOC_BASE, GPIOC_RESET_MASK>();
        #[expect(unsafe_code, reason = "apply verified pre-boot PORT_C table")]
        // SAFETY: `RegOpSection::PreGpio` holds compile-time SWD-checked `PORT_C` ops.
        unsafe {
            apply_reg_ops(RegOpSection::PreGpio)
        };

        if reset_flags.is_cold_boot() {
            // Wake immediately on button press (preserving the 4 s recovery hold check),
            // or latch PA2 unconditionally after a 500 ms settle window for BMS/charger wakes.
            let _ = wait_button(
                &periph.tick,
                Pin::<GPIOC_BASE, 3>::new().bit(),
                COLD_BOOT_WAIT_MS,
                1,
            );
        }

        gpio::reset_pins::<GPIOA_BASE, 0x0008>();
        gpio::set_pins::<GPIOA_BASE, 0x0006>();
        gpio::reset_pins::<GPIOD_BASE, { 1 << 4 }>();
        #[expect(unsafe_code, reason = "apply verified post-boot PORT_A/B/D table")]
        // SAFETY: `RegOpSection::PostGpio` holds compile-time SWD-checked `PORT_A/B/D` ops.
        unsafe {
            apply_reg_ops(RegOpSection::PostGpio)
        };

        if let Some(entry) = maintenance(&periph.uart1, &periph.tick, reset_flags)
            && lock_ports()
        {
            // Arm software IWDG (~3.0 s: Div256 + 1335) before booting app, then jump.
            Watchdog::start(IwdgPrescaler::Div256, IWDG_RELOAD_3S);
            #[expect(
                unsafe_code,
                reason = "jump to verified app Thumb entry with locked GPIO"
            )]
            // SAFETY: Only full verification yields a VerifiedEntry. GPIO is locked
            // and IRQs remain disabled.
            unsafe {
                system::jump_with_msp(hk32f030m::INITIAL_MSP, entry.address())
            }
        }
        power_off(&periph.tick);
    }
}
