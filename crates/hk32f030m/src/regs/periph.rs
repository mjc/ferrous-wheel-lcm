//! HK32F030M `IWDG`, `TIM1`, `USART1`, `SysTick`, and system/debug register
//! definitions and validated configuration newtypes.

use core::num::NonZeroU32;

/// Frequency of the internal high-speed oscillator (`HSI`), in hertz.
pub const HSI_HZ: u32 = 32_000_000;
/// `USART1` baud rate shared by the firmware and its host tools.
pub const UART_BAUD_RATE: u32 = 115_200;

/// Cortex-M0 `SCB->CPUID` address (ARMv6-M ARM §B3.2).
pub const SCB_CPUID: u32 = 0xe000_ed00;
/// Cortex-M0 `SCB->AIRCR` address (ARMv6-M ARM §B3.2.6).
pub const SCB_AIRCR: u32 = 0xe000_ed0c;
/// `SCB->AIRCR` reset request: `VECTKEY` (`0x05FA << 16`) | `SYSRESETREQ`
/// (`1 << 2`). Cortex-M0 has no `PRIGROUP` field.
pub const SCB_AIRCR_SYSRESETREQ: u32 = 0x05fa_0004;

/// Cortex-M0 `SysTick` control and status register (`SYST_CSR`).
pub const SYST_CSR: u32 = 0xe000_e010;
/// Cortex-M0 `SysTick` reload value register (`SYST_RVR`).
pub const SYST_RVR: u32 = 0xe000_e014;
/// Cortex-M0 `SysTick` current value register (`SYST_CVR`).
pub const SYST_CVR: u32 = 0xe000_e018;
/// `SYST_CSR.ENABLE` (bit 0) | `SYST_CSR.CLKSOURCE` (bit 2, processor clock),
/// with the `SysTick` interrupt left disabled.
pub const SYST_CSR_ENABLE_CLKSOURCE: u32 = (1 << 0) | (1 << 2);

/// `CPUID.PARTNO` field mask (`bits 15:4`).
pub const CPUID_PARTNO_MASK: u32 = 0x0000_fff0;
/// `CPUID.PARTNO` field shift.
pub const CPUID_PARTNO_SHIFT: u32 = 4;
/// Unshifted `CPUID.PARTNO` value of a Cortex-M0.
pub const CPUID_PARTNO_CM0: u32 = 0xc20;
/// `CPUID` mask selecting `IMPLEMENTER` (`bits 31:24`) and `PARTNO`, ignoring
/// the variant, architecture, and revision fields.
pub const CPUID_IMPLEMENTER_PARTNO_MASK: u32 = 0xff00_0000 | CPUID_PARTNO_MASK;
/// Masked `CPUID` value of an Arm (`0x41`) Cortex-M0.
pub const CPUID_ARM_CORTEX_M0: u32 = 0x4100_0000 | (CPUID_PARTNO_CM0 << CPUID_PARTNO_SHIFT);

const _: () = assert!(CPUID_IMPLEMENTER_PARTNO_MASK == 0xff00_fff0);
const _: () = assert!(CPUID_ARM_CORTEX_M0 == 0x4100_c200);

/// HK32F030M `DBGMCU_IDCODE` register address. Readable over SWD when
/// [`rcc::APB2ENR_DBGMCUEN`](super::rcc::APB2ENR_DBGMCUEN) is set.
pub const DBGMCU_IDCODE: u32 = 0x4001_5800;
/// `DBGMCU_IDCODE.DEV_ID` field mask (`bits 11:0`).
pub const DBGMCU_DEV_ID_MASK: u32 = 0x0fff;
/// `DEV_ID` reported by the HK32F030M (DFP 1.0.17 SVD; shared by multiple parts).
pub const HK32F030M_DEV_ID: u32 = 3;

/// Base address of the ADC1 peripheral (`0x4001_2400`).
pub const ADC1_BASE: u32 = 0x4001_2400;

/// ADC1 register offsets and control/status bits.
pub mod adc1 {
    /// `ADC_ISR` offset (`+0x00`): interrupt and status flags.
    pub const ISR: u32 = 0x00;
    /// `ADC_CR` offset (`+0x08`): converter control.
    pub const CR: u32 = 0x08;
    /// `ADC_CFGR1` offset (`+0x0C`): conversion configuration.
    pub const CFGR1: u32 = 0x0c;
    /// `ADC_CFGR2` offset (`+0x10`): ADC clock mode configuration.
    pub const CFGR2: u32 = 0x10;
    /// `ADC_SMPR` offset (`+0x14`): sample time selection.
    pub const SMPR: u32 = 0x14;
    /// `ADC_CHSELR` offset (`+0x28`): channel selection.
    pub const CHSELR: u32 = 0x28;
    /// `ADC_DR` offset (`+0x40`): conversion result.
    pub const DR: u32 = 0x40;
    /// `ADC_DR.DATA` mask for a right-aligned 12-bit result.
    pub const DR_DATA_MASK: u32 = 0x0fff;
    /// `ADC_ISR.ADRDY` (bit 0): ADC ready flag.
    pub const ISR_ADRDY: u32 = 1 << 0;
    /// `ADC_ISR.EOC` (bit 2): conversion complete flag.
    pub const ISR_EOC: u32 = 1 << 2;
    /// `ADC_CR.ADEN` (bit 0): ADC enable.
    pub const CR_ADEN: u32 = 1 << 0;
    /// `ADC_CR.ADDIS` (bit 1): ADC disable request.
    pub const CR_ADDIS: u32 = 1 << 1;
    /// `ADC_CR.ADSTART` (bit 2): start regular conversion.
    pub const CR_ADSTART: u32 = 1 << 2;
    /// `ADC_CR.ADCAL` (bit 31): start calibration.
    pub const CR_ADCAL: u32 = 1 << 31;
    /// `ADC_CFGR2.CKMODE` field mask (`bits 31:30`).
    pub const CFGR2_CKMODE_MASK: u32 = 0b11 << 30;
    /// `ADC_CFGR2.CKMODE`: synchronous `PCLK / 4` (`0b10` at bits `31:30`, 8 MHz at 32 MHz `PCLK`).
    pub const CFGR2_CKMODE_PCLK_DIV4: u32 = 0b10 << 30;
    /// `ADC_SMPR.SMP` (bits 2:0): longest 239.5-cycle sample time.
    pub const SMPR_239_5_CYCLES: u32 = 0b111;
    /// Channel selection bit for ADC channel 4 (`PD2` / `AIN4` on HK32F030MF4P6 TSSOP-20).
    pub const CHSEL_4: u32 = 1 << 4;
}

/// Base address of the Independent Watchdog (`IWDG`, `0x4000_3000`).
pub const IWDG_BASE: u32 = 0x4000_3000;
/// Exclusive end of the `IWDG` register block (`0x4000_3400`).
pub const IWDG_END: u32 = 0x4000_3400;
/// Watchdog key register (`IWDG_KR`, `0x4000_3000`).
pub const IWDG_KR: u32 = IWDG_BASE;
/// Watchdog status register (`IWDG_SR`, `0x4000_300C`).
pub const IWDG_SR_ADDR: u32 = IWDG_BASE + iwdg::SR;
/// Magic value written to `IWDG_KR` to reload ("pet") the watchdog counter.
///
/// Apps may write only this value to `IWDG_KR` to keep the chip from
/// resetting; unlocking (`0x5555`) or reconfiguring `IWDG` is rejected.
pub const IWDG_KEY_RELOAD: u32 = 0xaaaa;
/// Magic value written to `IWDG_KR` to unlock `IWDG_PR` and `IWDG_RLR`.
pub const IWDG_KEY_UNLOCK: u32 = 0x5555;
/// Magic value written to `IWDG_KR` to start the independent watchdog.
pub const IWDG_KEY_START: u32 = 0xcccc;

/// Independent Watchdog (`IWDG`) register offsets.
pub mod iwdg {
    /// `IWDG_KR` offset (`+0x00`).
    pub const KR: u32 = 0x00;
    /// `IWDG_PR` offset (`+0x04`): prescaler (`6` = `/256`).
    pub const PR: u32 = 0x04;
    /// `IWDG_RLR` offset (`+0x08`): 12-bit reload value.
    pub const RLR: u32 = 0x08;
    /// `IWDG_SR` offset (`+0x0C`): prescaler/reload update status flags.
    pub const SR: u32 = 0x0c;
    /// `IWDG_SR.PVU` (bit 0): prescaler value update in progress.
    pub const SR_PVU: u32 = 1 << 0;
    /// `IWDG_SR.RVU` (bit 1): reload counter value update in progress.
    pub const SR_RVU: u32 = 1 << 1;
    /// Prescaler divider `/256` (~445 Hz tick at HK32's ~114 kHz LSI).
    pub const PR_DIV256: u32 = 6;
    /// Maximum 12-bit `IWDG_RLR` reload value (`0x0FFF`).
    pub const MAX_RELOAD: u16 = 0x0fff;
}

/// Valid `IWDG_PR` prescaler dividers (`0..=6`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum IwdgPrescaler {
    /// Divide LSI by 4 (`PR = 0`).
    Div4 = 0,
    /// Divide LSI by 8 (`PR = 1`).
    Div8 = 1,
    /// Divide LSI by 16 (`PR = 2`).
    Div16 = 2,
    /// Divide LSI by 32 (`PR = 3`).
    Div32 = 3,
    /// Divide LSI by 64 (`PR = 4`).
    Div64 = 4,
    /// Divide LSI by 128 (`PR = 5`).
    Div128 = 5,
    /// Divide LSI by 256 (`PR = 6`, ~445 Hz tick at HK32's ~114 kHz LSI).
    Div256 = 6,
}

#[inline]
const fn widen_u16_to_u32(value: u16) -> u32 {
    let [b0, b1] = value.to_le_bytes();
    u32::from_le_bytes([b0, b1, 0, 0])
}

#[inline]
const fn widen_u16_to_u64(value: u16) -> u64 {
    let [b0, b1] = value.to_le_bytes();
    u64::from_le_bytes([b0, b1, 0, 0, 0, 0, 0, 0])
}

#[inline]
const fn widen_u32_to_u64(value: u32) -> u64 {
    let [b0, b1, b2, b3] = value.to_le_bytes();
    u64::from_le_bytes([b0, b1, b2, b3, 0, 0, 0, 0])
}

impl IwdgPrescaler {
    /// Raw 3-bit `IWDG_PR` register encoding.
    #[must_use]
    pub const fn raw(self) -> u32 {
        match self {
            Self::Div4 => 0,
            Self::Div8 => 1,
            Self::Div16 => 2,
            Self::Div32 => 3,
            Self::Div64 => 4,
            Self::Div128 => 5,
            Self::Div256 => iwdg::PR_DIV256,
        }
    }
}

/// Validated 12-bit `IWDG_RLR` reload counter (`0..=4095`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IwdgReload(u16);

impl IwdgReload {
    /// Construct a validated 12-bit watchdog reload value.
    ///
    /// # Panics
    ///
    /// Panics if `ticks > 0x0FFF`.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "panicking const constructor complements fallible try_new"
    )]
    pub const fn new(ticks: u16) -> Self {
        Self::try_new(ticks).expect("IWDG_RLR must fit in 12 bits")
    }

    /// Fallible constructor for runtime-computed watchdog reload values.
    #[must_use]
    pub const fn try_new(ticks: u16) -> Option<Self> {
        if ticks <= iwdg::MAX_RELOAD {
            Some(Self(ticks))
        } else {
            None
        }
    }

    /// Raw 12-bit reload counter value.
    #[must_use]
    pub const fn raw(self) -> u32 {
        widen_u16_to_u32(self.0)
    }
}

/// Base address of `TIM1` (`0x4001_2C00`).
pub const TIM1_BASE: u32 = 0x4001_2c00;

/// Advanced timer `TIM1` register offsets and PWM helpers.
pub mod tim1 {
    /// `TIM1_CR1` (`+0x00`): counter enable.
    pub const CR1: u32 = 0x00;
    /// `TIM1_CR2` (`+0x04`): idle output states.
    pub const CR2: u32 = 0x04;
    /// `TIM1_EGR` (`+0x14`): event generation (`UG`).
    pub const EGR: u32 = 0x14;
    /// `TIM1_CCMR1` (`+0x18`): capture/compare mode 1.
    pub const CCMR1: u32 = 0x18;
    /// `TIM1_CCER` (`+0x20`): capture/compare enable and polarity.
    pub const CCER: u32 = 0x20;
    /// `TIM1_PSC` (`+0x28`): prescaler.
    pub const PSC: u32 = 0x28;
    /// `TIM1_ARR` (`+0x2C`): auto-reload period.
    pub const ARR: u32 = 0x2c;
    /// `TIM1_CCR2` (`+0x38`): channel 2 compare value.
    pub const CCR2: u32 = 0x38;
    /// `TIM1_BDTR` (`+0x44`): break and dead-time (`MOE`).
    pub const BDTR: u32 = 0x44;

    /// `TIM1_PSC` value dividing 32 MHz `PCLK` down to a 1 MHz timer tick.
    pub const PSC_DIV_32: u32 = 31;
    /// `TIM1_CR1.CEN`: counter enable (bit 0).
    pub const CR1_CEN: u32 = 1 << 0;
    /// `TIM1_CR1.ARPE`: auto-reload preload enable (bit 7).
    pub const CR1_ARPE: u32 = 1 << 7;
    /// `TIM1_CR2.OIS2`: output idle state 2 high, `OIS2N` low (bit 10).
    ///
    /// On HK32F030MF4P6 TSSOP-20, `PB4 AF3` is **`TIM1_CH2N`** (complementary output).
    pub const CR2_OIS2_SET: u32 = 1 << 10;
    /// `TIM1_EGR.UG`: update generation (bit 0).
    pub const EGR_UG: u32 = 1 << 0;
    /// `TIM1_CCMR1.OC2PE`: output compare 2 preload enable (bit 11).
    pub const CCMR1_OC2PE: u32 = 1 << 11;
    /// `TIM1_CCMR1.OC2M`: PWM mode 2 (`0b111` at bits `14:12`).
    pub const CCMR1_OC2M_PWM2: u32 = 0b111 << 12;
    /// `TIM1_CCER`: channel 2 main and complementary (`TIM1_CH2N`) outputs
    /// enabled, active low (`CC2E | CC2P | CC2NE | CC2NP`, bits `7:4`).
    ///
    /// Matches the original Floatwheel configuration; `PB4 AF3` drives `CH2N`.
    pub const CCER_CH2_ACTIVE_LOW: u32 = (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7);
    /// `TIM1_BDTR.MOE`: main output enable (bit 15).
    pub const BDTR_MOE: u32 = 1 << 15;
}

/// Base address of `USART1` (`0x4001_3800`).
pub const USART1_BASE: u32 = 0x4001_3800;

/// `USART1` register offsets and status bits.
pub mod usart1 {
    /// `USART1_CR1` (`+0x00`): enable, TX/RX enable (`UE | RE | TE = 13`).
    pub const CR1: u32 = 0x00;
    /// `USART1_BRR` (`+0x0C`): baud rate divider.
    pub const BRR: u32 = 0x0c;
    /// `USART1_ISR` (`+0x1C`): interrupt and status register.
    pub const ISR: u32 = 0x1c;
    /// `USART1_ICR` (`+0x20`): interrupt flag clear register.
    pub const ICR: u32 = 0x20;
    /// `USART1_RDR` (`+0x24`): receive data register.
    pub const RDR: u32 = 0x24;
    /// `USART1_TDR` (`+0x28`): transmit data register.
    pub const TDR: u32 = 0x28;

    /// `USART1_CR1`: `UE | RE | TE`.
    pub const CR1_ENABLE_TX_RX: u32 = (1 << 0) | (1 << 2) | (1 << 3);
    /// `USART1_ISR`: parity, framing, noise, and overrun error bits (`PE | FE | NF | ORE`).
    pub const ISR_ERRORS: u32 = 0x0f;
    /// `USART1_ISR.RXNE`: receive data register not empty (bit 5).
    pub const ISR_RXNE: u32 = 1 << 5;
    /// `USART1_ISR.TC`: transmission complete (bit 6).
    pub const ISR_TC: u32 = 1 << 6;
    /// `USART1_ISR.TXE`: transmit data register empty (bit 7).
    pub const ISR_TXE: u32 = 1 << 7;
}

/// Validated 16-bit `USART1_BRR` oversampling-by-16 divider (`16..=65535`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BaudDivider(u16);

impl BaudDivider {
    /// Minimum legal `USART_BRR` value in 16x oversampling mode.
    pub const MIN: u16 = 16;

    /// Construct a validated `USART1_BRR` divider (`>= 16`).
    ///
    /// # Panics
    ///
    /// Panics if `brr < 16`.
    #[must_use]
    pub const fn new(brr: u16) -> Self {
        assert!(brr >= Self::MIN, "USART_BRR must be >= 16");
        Self(brr)
    }

    /// Compute the nearest rounded `USART1_BRR` divider for `(pclk_hz, baud)`.
    ///
    /// # Panics
    ///
    /// Panics if the rounded divider falls outside `16..=65535`.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "panicking const constructor complements fallible try_from_pclk"
    )]
    pub const fn from_pclk(pclk_hz: u32, baud: NonZeroU32) -> Self {
        Self::try_from_pclk(pclk_hz, baud).expect("USART baud divider out of 16..=65535 range")
    }

    /// Fallible rounded `USART1_BRR` calculation for `(pclk_hz, baud)`.
    #[must_use]
    pub const fn try_from_pclk(pclk_hz: u32, baud: NonZeroU32) -> Option<Self> {
        let pclk = widen_u32_to_u64(pclk_hz);
        let baud_u64 = widen_u32_to_u64(baud.get());
        let rounded = (pclk + (baud_u64 / 2)) / baud_u64;
        if rounded < widen_u16_to_u64(Self::MIN) || rounded > widen_u16_to_u64(u16::MAX) {
            return None;
        }
        let [b0, b1, ..] = rounded.to_le_bytes();
        Some(Self(u16::from_le_bytes([b0, b1])))
    }

    /// Raw 16-bit `USART1_BRR` register value.
    #[must_use]
    pub const fn raw(self) -> u32 {
        widen_u16_to_u32(self.0)
    }
}

/// Validated 24-bit Cortex-M0 `SysTick` reload register (`SYST_RVR`, `1..=0x00FF_FFFF`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SysTickReload(u32);

impl SysTickReload {
    /// Maximum 24-bit `SYST_RVR` value (`0x00FF_FFFF`).
    pub const MAX: u32 = 0x00ff_ffff;

    /// Construct a validated 24-bit `SysTick` reload value.
    ///
    /// # Panics
    ///
    /// Panics if `reload == 0` or `reload > 0x00FF_FFFF`.
    #[must_use]
    pub const fn new(reload: u32) -> Self {
        assert!(
            reload >= 1 && reload <= Self::MAX,
            "SYST_RVR reload must be in 1..=0x00FF_FFFF"
        );
        Self(reload)
    }

    /// Compute `SYST_RVR = (sysclk_hz / tick_hz) - 1` for an exact tick frequency.
    ///
    /// # Panics
    ///
    /// Panics if `sysclk_hz` is not evenly divisible by
    /// `tick_hz`, `sysclk_hz < 2 * tick_hz`, or the reload exceeds 24 bits.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "panicking const constructor complements fallible try_from_hz"
    )]
    pub const fn from_hz(sysclk_hz: u32, tick_hz: NonZeroU32) -> Self {
        Self::try_from_hz(sysclk_hz, tick_hz)
            .expect("SysTick reload invalid (check non-zero exact divisor and 24-bit range)")
    }

    /// Fallible exact `SYST_RVR` calculation for `(sysclk_hz, tick_hz)`.
    ///
    /// Returns `None` if `sysclk_hz` is not evenly divisible
    /// by `tick_hz`, `sysclk_hz / tick_hz < 2`, or the reload exceeds 24 bits.
    #[must_use]
    pub const fn try_from_hz(sysclk_hz: u32, tick_hz: NonZeroU32) -> Option<Self> {
        let tick_hz = tick_hz.get();
        if !sysclk_hz.is_multiple_of(tick_hz) {
            return None;
        }
        let ticks = sysclk_hz / tick_hz;
        if ticks < 2 {
            return None;
        }
        let reload = ticks - 1;
        if reload > Self::MAX {
            return None;
        }
        Some(Self(reload))
    }

    /// Raw 24-bit `SYST_RVR` register value.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}
