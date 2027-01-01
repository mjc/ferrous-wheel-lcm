//! Compile-time checked RCC and GPIO setup tables.
use hk32f030m::hal::mmio;
use hk32f030m::regs::{
    AlternateFunction, GPIO_AFRL, GPIO_MODER, GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR, GPIOA_BASE,
    GPIOB_BASE, GPIOC_BASE, GPIOD_BASE, GpioPort, OutputSpeed, OutputType, Pin, PinMode,
    PortConfig, Pull, RCC_BASE, RegisterUpdate, is_swd_safe_1bit, is_swd_safe_2bit,
    is_swd_safe_afrl, rcc,
};

const AF1: AlternateFunction = AlternateFunction::Af1;
const AF3: AlternateFunction = AlternateFunction::Af3;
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
pub(super) const GPIOC_RESET_MASK: u32 = HEADLIGHTS;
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

const fn verify_reg_ops(ops: &[u8], start: usize, want_tag: u8, want_clear: u32, want_set: u32) {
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
pub(super) enum RegOpSection {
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
pub(super) unsafe fn apply_reg_ops(section: RegOpSection) {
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
