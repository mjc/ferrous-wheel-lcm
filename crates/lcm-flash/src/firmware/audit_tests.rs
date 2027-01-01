use super::*;
use crate::chip::{
    CHARGER_ENABLE_PIN, FLASH_BASE, GPIO_BRR, GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE,
    INITIAL_MSP, OPT_KEY1, OPT_KEY2,
};
const CODE_OFFSET: usize = VECTORS_LEN + 8;
use lcm_protocol::update::{APP_BASE, APP_MARKER, BOOTLOADER_MARKER};

fn build_thumb_image(base: u32, marker: Option<&[u8; 8]>, insns: &[u16], pool: &[u32]) -> Vec<u8> {
    let code_off = if marker.is_some() { CODE_OFFSET } else { 16 };
    let mut out = vec![0u8; code_off];
    out[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    let entry = base + u32::try_from(code_off).unwrap() + 1;
    let vec_count = if marker.is_some() {
        MAX_VECTOR_SLOTS
    } else {
        4
    };
    for i in 1..vec_count {
        out[i * 4..i * 4 + 4].copy_from_slice(&entry.to_le_bytes());
    }
    if let Some(m) = marker {
        out[VECTORS_LEN..VECTORS_LEN + 8].copy_from_slice(m);
    }
    for &hw in insns {
        out.extend_from_slice(&hw.to_le_bytes());
    }
    while !out.len().is_multiple_of(4) {
        out.extend_from_slice(&0x46c0u16.to_le_bytes());
    }
    for &w in pool {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

/// Small Thumb-1 assembler helpers for readable startup fixtures.
const fn ldr_lit(rt: u16, imm_words: u16) -> u16 {
    0x4800 | ((rt & 7) << 8) | (imm_words & 0xff)
}
const fn ldr_imm(rt: u16, rn: u16, byte_off: u32) -> u16 {
    0x6800 | ((((byte_off / 4) & 0x1f) as u16) << 6) | ((rn & 7) << 3) | (rt & 7)
}
const fn str_imm(rt: u16, rn: u16, byte_off: u32) -> u16 {
    0x6000 | ((((byte_off / 4) & 0x1f) as u16) << 6) | ((rn & 7) << 3) | (rt & 7)
}
const fn movs_imm(rd: u16, imm8: u16) -> u16 {
    0x2000 | ((rd & 7) << 8) | (imm8 & 0xff)
}
const fn orrs(rd: u16, rm: u16) -> u16 {
    0x4300 | ((rm & 7) << 3) | (rd & 7)
}
const fn bics(rd: u16, rm: u16) -> u16 {
    0x4380 | ((rm & 7) << 3) | (rd & 7)
}

fn patch_literal_refs(
    code: &mut [u16],
    code_off: usize,
    pool_off: usize,
    refs: &[(usize, u16, usize)],
) {
    for &(idx, rt, pool_idx) in refs {
        let pc = FLASH_BASE + u32::try_from(code_off + idx * 2).unwrap();
        let target = FLASH_BASE + u32::try_from(pool_off + pool_idx * 4).unwrap();
        let imm_words = u16::try_from((target - ((pc + 4) & !3)) / 4).unwrap();
        code[idx] = ldr_lit(rt, imm_words);
    }
}

/// Build a realistic GCC-style HK32F030MF4P6 standalone startup binary:
/// RCC clocks, GPIOA/C/D init (preserving PA13/PA14 and PD5 SWDIO), USART1,
/// and `SysTick` setup, plus an optional trailing fault instruction sequence.
fn build_gcc_startup_fixture(extra_insns: &[u16], extra_pool: &[u32]) -> Vec<u8> {
    const USART1_BASE: u32 = 0x4001_3800;
    const SYSTICK_BASE: u32 = 0xe000_e010;
    const CODE_OFF: usize = 16;

    let mut code = vec![
        // RCC_AHBENR (offset 0x14): enable GPIOA/B/C/D clocks
        0u16, // ldr r0, =RCC_BASE
        ldr_imm(1, 0, 0x14),
        0, // ldr r2, =0x001e_0000
        orrs(1, 2),
        str_imm(1, 0, 0x14),
        // RCC_APB2ENR (offset 0x18): enable USART1 clock
        ldr_imm(1, 0, 0x18),
        0, // ldr r2, =0x0000_4000
        orrs(1, 2),
        str_imm(1, 0, 0x18),
        // GPIOA: safe RMW on MODER for PA2/PA3 (leaves PA13/PA14 SWD untouched)
        0, // ldr r0, =GPIOA_BASE
        ldr_imm(1, 0, GPIO_MODER),
        movs_imm(2, 0xf0),
        bics(1, 2),
        movs_imm(2, 0xa0),
        orrs(1, 2),
        str_imm(1, 0, GPIO_MODER),
        // Adversarial fixture: configure PC5 as an output, then clear it via BRR.
        0, // ldr r0, =GPIOC_BASE
        movs_imm(1, 0x04),
        0x0209, // lsls r1, r1, #8 (0x0400 -> PC5 output)
        str_imm(1, 0, GPIO_MODER),
        movs_imm(1, u16::try_from(CHARGER_ENABLE_PIN.bit()).unwrap()),
        str_imm(1, 0, GPIO_BRR),
        // GPIOD: safe RMW on MODER for PD1/PD6 (preserves PD5 SWDIO)
        0, // ldr r0, =GPIOD_BASE
        ldr_imm(1, 0, GPIO_MODER),
        0, // ldr r2, =0x0000_300c
        bics(1, 2),
        str_imm(1, 0, GPIO_MODER),
        // USART1: BRR (0x0c) and CR1 (0x00)
        0, // ldr r0, =USART1_BASE
        movs_imm(1, 0x68),
        str_imm(1, 0, 0x0c),
        movs_imm(1, 0x0d), // UE | TE | RE
        str_imm(1, 0, 0x00),
        // SysTick: LOAD (0x04), VAL (0x08), CTRL (0x00)
        0, // ldr r0, =SYSTICK_BASE
        0, // ldr r1, =47_999
        str_imm(1, 0, 0x04),
        movs_imm(1, 0),
        str_imm(1, 0, 0x08),
        movs_imm(1, 0x07), // ENABLE | TICKINT | CLKSOURCE
        str_imm(1, 0, 0x00),
    ];

    let mut pool = vec![
        RCC_BASE,
        0x001e_0000,
        0x0000_4000,
        GPIOA_BASE,
        GPIOC_BASE,
        GPIOD_BASE,
        0x0000_300c,
        USART1_BASE,
        SYSTICK_BASE,
        47_999,
    ];
    let mut pool_refs: Vec<(usize, u16, usize)> = vec![
        (0, 0, 0),
        (2, 2, 1),
        (6, 2, 2),
        (9, 0, 3),
        (16, 0, 4),
        (22, 0, 5),
        (24, 2, 6),
        (27, 0, 7),
        (32, 0, 8),
        (33, 1, 9),
    ];

    let extra_start = code.len();
    code.extend_from_slice(extra_insns);
    code.push(0xe7fe); // b .
    if !code.len().is_multiple_of(2) {
        code.push(0x46c0); // nop padding to 4-byte align literal pool
    }
    let pool_off = CODE_OFF + code.len() * 2;
    let extra_pool_base = pool.len();
    pool.extend_from_slice(extra_pool);

    for (rel, &hw) in code[extra_start..].iter().enumerate() {
        if hw & 0xf8ff == 0x48ff {
            pool_refs.push((extra_start + rel, (hw >> 8) & 7, extra_pool_base));
        } else if hw & 0xf8ff == 0x48fe {
            pool_refs.push((extra_start + rel, (hw >> 8) & 7, extra_pool_base + 1));
        }
    }
    patch_literal_refs(&mut code, CODE_OFF, pool_off, &pool_refs);

    build_thumb_image(FLASH_BASE, None, &code, &pool)
}

#[test]
fn app_allows_gpioa_bsrr_brr_and_usart_tx() {
    // movs r0, #0x48; lsls r0, r0, #24; movs r1, #2; str r1, [r0, #0x18]; str r1, [r0, #0x28]; b .
    let img = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x2048, 0x0600, 0x2102, 0x6181, 0x6281, 0xe7fe],
        &[],
    );
    verify_binary(Policy::App, APP_BASE, &img).unwrap();
}

#[test]
fn audit_rejects_partial_protected_register_stores() {
    // STRB r1, [r0, #1] and STRH r1, [r0, #2].
    for store in [0x7041, 0x8041] {
        let image = |base, marker, target| {
            build_thumb_image(base, marker, &[0x4801, 0x2102, store, 0xe7fe], &[target])
        };

        // The byte store reaches OPTWRE (bit 9) through FLASH_CR + 1.
        let flash_cr = image(FLASH_BASE, None, FLASH_CR);
        assert!(matches!(
            verify_binary(Policy::Standalone, FLASH_BASE, &flash_cr),
            Err(AuditError::ForbiddenFlashCrOptionBits { .. })
        ));
        assert!(matches!(
            verify_binary(Policy::App, FLASH_BASE, &flash_cr),
            Err(AuditError::ForbiddenAppFlashCrWrite { .. })
        ));

        for register in [
            GPIO_MODER,
            GPIO_OTYPER,
            GPIO_OSPEEDR,
            GPIO_PUPDR,
            GPIO_AFRL,
            GPIO_AFRH,
        ] {
            for port in [GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE] {
                let gpio = image(FLASH_BASE, None, port + register);
                for policy in [Policy::Standalone, Policy::App] {
                    assert!(matches!(
                        verify_binary(policy, FLASH_BASE, &gpio),
                        Err(AuditError::ForbiddenPartialGpioWrite { .. })
                    ));
                }
            }
        }

        // Apps must not reach the PC5 charger output through ODR or BSRR.
        let odr = image(APP_BASE, Some(APP_MARKER), GPIOC_BASE + GPIO_ODR);
        assert!(matches!(
            verify_binary(Policy::App, APP_BASE, &odr),
            Err(AuditError::ForbiddenAppGpiocOdrWrite { .. })
        ));
        let bsrr = image(APP_BASE, Some(APP_MARKER), GPIOC_BASE + GPIO_BSRR);
        assert!(matches!(
            verify_binary(Policy::App, APP_BASE, &bsrr),
            Err(AuditError::ForbiddenAppGpiocBsrrWrite { .. })
        ));

        // Output writes on ports without a protected output stay allowed.
        let port_a = image(FLASH_BASE, None, GPIOA_BASE + GPIO_ODR);
        verify_binary(Policy::Standalone, FLASH_BASE, &port_a).unwrap();
    }
}

#[test]
fn protected_flash_registers_reject_every_store_width() {
    // ldr r0, =target - 8; adds r0, #8; movs r1, #0; store r1, [r0]; b .
    // Computing the address keeps the literal scan from rejecting it first.
    for store in [0x7001, 0x8001, 0x6001] {
        for policy in [Policy::Standalone, Policy::App] {
            let image = |target: u32| {
                build_thumb_image(
                    FLASH_BASE,
                    None,
                    &[0x4802, 0x3008, 0x2100, store, 0xe7fe, 0x46c0],
                    &[target - 8],
                )
            };
            assert!(matches!(
                verify_binary(policy, FLASH_BASE, &image(OPT_BYTES_BASE)),
                Err(AuditError::ForbiddenOptionBytesWrite { .. })
            ));
            assert!(matches!(
                verify_binary(policy, FLASH_BASE, &image(FLASH_OPTKEYR)),
                Err(AuditError::ForbiddenOptKeyRegWrite { .. })
            ));
        }
    }

    // Full-word writes that leave FLASH_CR clear remain valid.
    let safe = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4801, 0x2100, 0x6001, 0xe7fe],
        &[FLASH_CR],
    );
    verify_binary(Policy::Standalone, FLASH_BASE, &safe).unwrap();
}

#[test]
fn indirect_call_checks_mmio_helpers() {
    // r0 = GPIOB_MODER, r1 = 0, then BLX r2. The call follows the common
    // write(addr, value) convention and must not hide the protected write.
    let img = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4801, 0x2100, 0x4790, 0xe7fe],
        &[GPIOB_BASE + GPIO_MODER],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &img),
        Err(AuditError::ForbiddenSwdWrite { .. })
    ));
}

#[test]
fn indirect_call_forgets_r4_and_r12() {
    // Set a register to 0, BLX r3, then store that register to GPIOC_BSRR.
    // The callee may have changed it to set PC5, so the store must be rejected.
    let through_r12 = [
        0x2100, 0x468c, 0x4798, 0x4802, 0x4662, 0x6002, 0xe7fe, 0x46c0,
    ];
    let through_r4 = [
        0x2400, 0x46c0, 0x4798, 0x4802, 0x46c0, 0x6004, 0xe7fe, 0x46c0,
    ];
    for insns in [through_r12, through_r4] {
        let pool = [GPIOC_BASE + GPIO_BSRR];
        let img = build_thumb_image(APP_BASE, Some(APP_MARKER), &insns, &pool);
        assert!(matches!(
            verify_binary(Policy::App, APP_BASE, &img),
            Err(AuditError::ForbiddenAppGpiocBsrrWrite { .. })
        ));

        // Without the call the same known-zero store is allowed.
        let mut no_call = insns;
        no_call[2] = 0x46c0;
        let img = build_thumb_image(APP_BASE, Some(APP_MARKER), &no_call, &pool);
        verify_binary(Policy::App, APP_BASE, &img).unwrap();
    }
}

#[test]
fn app_rejects_gpioa_moder_via_literal_and_shift() {
    // Shift: movs r0, #0x48; lsls r0, #24; movs r1, #0x14; str r1, [r0, #0]; b .
    let shift = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x2048, 0x0600, 0x2114, 0x6001, 0xe7fe],
        &[],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &shift),
        Err(AuditError::ForbiddenSwdWrite {
            register: GpioRegister::Moder,
            ..
        })
    ));

    // Literal pool: ldr r0, [pc, #4]; movs r1, #0x14; str r1, [r0, #0]; b .
    let lit = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x2114, 0x6001, 0xe7fe],
        &[GPIOA_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &lit),
        Err(AuditError::ForbiddenSwdWrite {
            register: GpioRegister::Moder,
            ..
        })
    ));
}

#[test]
fn app_rejects_gpioc_bsrr_gpiod_afrl_and_flash_ctrl() {
    // GPIOC_BSRR setting PC5 (0x20) must still be rejected:
    // ldr r0, [pc, #4]; movs r1, #0x20; str r1, [r0, #0x18]; b .
    let pc5 = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x2120, 0x6181, 0xe7fe],
        &[GPIOC_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &pc5),
        Err(AuditError::ForbiddenAppGpiocBsrrWrite { .. })
    ));

    // GPIOC_BSRR setting PC6/PC7 (0xc0, front/rear lights) is allowed:
    let lights = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x21c0, 0x6181, 0xe7fe],
        &[GPIOC_BASE],
    );
    verify_binary(Policy::App, APP_BASE, &lights).unwrap();

    // GPIOD_AFRL: ldr r0, [pc, #4]; movs r1, #1; str r1, [r0, #0x20]; b .
    let afrl = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x2101, 0x6201, 0xe7fe],
        &[GPIOD_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &afrl),
        Err(AuditError::ForbiddenAppGpioConfigWrite { .. })
    ));

    // FLASH_CTRL constant in app
    let flash = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x2101, 0x6001, 0xe7fe],
        &[FLASH_CTRL_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &flash),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            addr: FLASH_CTRL_BASE,
            ..
        })
    ));
}

#[test]
fn standalone_rejects_option_bytes_keys_optkeyr_and_flash_cr_option_bits() {
    // Raw C-style binary referencing STM32F4 Option Byte unlock key via literal pool.
    let key_img = build_thumb_image(FLASH_BASE, None, &[0x4800, 0xe7fe], &[STM32F4_OPT_KEY1]);
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &key_img),
        Err(AuditError::ForbiddenOptUnlockKeyConstant {
            value: STM32F4_OPT_KEY1,
            ..
        })
    ));

    // FLASH_OPTKEYR literal
    let optkeyr = build_thumb_image(FLASH_BASE, None, &[0x4800, 0xe7fe], &[FLASH_OPTKEYR]);
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &optkeyr),
        Err(AuditError::ForbiddenOptKeyRegConstant {
            value: FLASH_OPTKEYR,
            ..
        })
    ));

    // Option Bytes address literal
    let optaddr = build_thumb_image(FLASH_BASE, None, &[0x4800, 0xe7fe], &[OPT_BYTES_BASE]);
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &optaddr),
        Err(AuditError::ForbiddenOptionBytesConstant {
            value: OPT_BYTES_BASE,
            ..
        })
    ));

    // Computed Option Bytes write without literal:
    // ldr r0, [pc, #8] (0x1fff_f7f0); adds r0, #0x10; movs r1, #0xcc; strh r1, [r0, #0]; b .
    let computed = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4802, 0x3010, 0x21cc, 0x8001, 0xe7fe, 0x46c0],
        &[OPT_BYTES_BASE - 0x10],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &computed),
        Err(AuditError::ForbiddenOptionBytesWrite {
            addr: OPT_BYTES_BASE,
            ..
        })
    ));

    // FLASH_CR write with OPTPG (0x10):
    // ldr r0, [pc, #4]; movs r1, #0x10; str r1, [r0, #0x10]; b .
    let flash_cr = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4801, 0x2110, 0x6101, 0xe7fe],
        &[FLASH_CTRL_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &flash_cr),
        Err(AuditError::ForbiddenFlashCrOptionBits {
            bits: FlashCrOptionBits::OPTPG,
            ..
        })
    ));
}

#[test]
fn standalone_allows_normal_gpio_and_rejects_swd_pin_reconfiguration() {
    // Safe GPIOD RMW for PD1/PD6 (preserves PD5 SWDIO):
    // ldr r0, [pc, #8]; ldr r1, [r0, #0]; ldr r2, [pc, #8]; bics r1, r2; str r1, [r0, #0]; b .
    let safe_pd1 = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4802, 0x6801, 0x4a02, 0x4391, 0x6001, 0xe7fe],
        &[GPIOD_BASE, 0x0000_300c],
    );
    verify_binary(Policy::Standalone, FLASH_BASE, &safe_pd1).unwrap();

    // Unsafe GPIOD RMW clearing PD5 (SWDIO, bits 11:10 = 0x0c00):
    let bad_pd5 = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4802, 0x6801, 0x4a02, 0x4391, 0x6001, 0xe7fe],
        &[GPIOD_BASE, 0x0000_0c00],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &bad_pd5),
        Err(AuditError::ForbiddenSwdReadModifyWrite {
            pin_name: "PD5 (SWDIO)",
            register: GpioRegister::Moder,
            ..
        })
    ));

    // Unsafe GPIOB direct MODER overwrite clearing PB5 (SWCLK):
    let bad_swclk = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4801, 0x2100, 0x6001, 0xe7fe],
        &[GPIOB_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &bad_swclk),
        Err(AuditError::ForbiddenSwdWrite {
            pin_name: "PB5 (SWCLK)",
            register: GpioRegister::Moder,
            value: 0,
            ..
        })
    ));

    // Safe HSI trim read constant 0x1FFF_F820 is allowed in standalone
    let hsi_trim = build_thumb_image(
        FLASH_BASE,
        Some(BOOTLOADER_MARKER),
        &[0x4801, 0x6801, 0xe7fe, 0x46c0],
        &[0x1fff_f820],
    );
    verify_binary(Policy::Standalone, FLASH_BASE, &hsi_trim).unwrap();
}

#[test]
fn standalone_gcc_startup_fixture_passes_and_rejects_swd_or_option_bytes() {
    let ok = build_gcc_startup_fixture(&[], &[]);
    verify_binary(Policy::Standalone, FLASH_BASE, &ok)
        .expect("normal RCC + GPIOA/C/D + USART1 + SysTick startup must pass");

    // Touching PB5 (SWCLK) via GPIOB_MODER RMW must fail.
    let swclk_violation = build_gcc_startup_fixture(
        &[
            0x48ff, // ldr r0, =GPIOB_BASE
            ldr_imm(1, 0, GPIO_MODER),
            0x4afe, // ldr r2, =HK32_SWD_MOD_MASK
            bics(1, 2),
            str_imm(1, 0, GPIO_MODER),
        ],
        &[GPIOB_BASE, HK32_SWD_MOD_MASK],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &swclk_violation),
        Err(AuditError::ForbiddenSwdReadModifyWrite {
            pin_name: "PB5 (SWCLK)",
            register: GpioRegister::Moder,
            ..
        })
    ));

    // Touching PD5 (SWDIO) via GPIOD_AFRL remap must fail.
    let swdio_violation = build_gcc_startup_fixture(
        &[
            0x48ff, // ldr r0, =GPIOD_BASE
            0x49fe, // ldr r1, =HK32_SWD_AFRL_MASK
            str_imm(1, 0, GPIO_AFRL),
        ],
        &[GPIOD_BASE, HK32_SWD_AFRL_MASK],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &swdio_violation),
        Err(AuditError::ForbiddenSwdWrite {
            pin_name: "PD5 (SWDIO)",
            register: GpioRegister::AfrL,
            ..
        })
    ));

    // Setting FLASH_CR.OPTWRE (bit 9) must fail.
    let bad_optwre = build_gcc_startup_fixture(
        &[
            0x48ff, // ldr r0, =FLASH_CTRL_BASE
            ldr_imm(1, 0, 0x10),
            0x4afe, // ldr r2, =1 << 9 (OPTWRE)
            orrs(1, 2),
            str_imm(1, 0, 0x10),
        ],
        &[FLASH_CTRL_BASE, FlashCrOptionBits::OPTWRE.bits()],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &bad_optwre),
        Err(AuditError::ForbiddenFlashCrOptionBits {
            bits: FlashCrOptionBits::OPTWRE,
            ..
        })
    ));
}

#[test]
fn app_allows_iwdg_reload_only() {
    // Allowed: ldr r0, =IWDG_KR; ldr r1, =0xAAAA; str r1, [r0, #0]; b .
    let ok = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x4902, 0x6001, 0xe7fe],
        &[IWDG_KR, IWDG_KEY_RELOAD],
    );
    verify_binary(Policy::App, APP_BASE, &ok).unwrap();

    // Rejected: unlocking IWDG (0x5555) from an app.
    let unlock = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x4902, 0x6001, 0xe7fe],
        &[IWDG_KR, 0x5555],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &unlock),
        Err(AuditError::ForbiddenAppIwdgWrite { addr: IWDG_KR, .. })
    ));

    // Rejected: writing IWDG_PR (+0x04) from an app.
    let pr = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x2106, 0x6041, 0xe7fe],
        &[IWDG_KR],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &pr),
        Err(AuditError::ForbiddenAppIwdgWrite { .. })
    ));
}

#[test]
fn app_allows_rcc_and_data_eeprom_but_rejects_bricking_controls() {
    const APP_BASE: u32 = lcm_protocol::update::APP_BASE;
    const FLASH_ECR: u32 = FLASH_CTRL_BASE + hk32f030m::regs::flash::ECR;

    // RCC_APB2ENR gate (+0x18), FLASH_KEYR unlock keys, FLASH_ECR EEPROM modes (0x02/0x04),
    // and FLASH_CR RMW setting CR_STRT (0x40) / CR_LOCK (0x80) are permitted.
    let allowed = build_thumb_image(
        APP_BASE,
        None,
        &[
            0x4805, // ldr r0, [pc, #20] -> RCC_BASE
            0x2101, // movs r1, #1
            0x6181, // str r1, [r0, #0x18] (RCC_APB2ENR)
            0x4a05, // ldr r2, [pc, #20] -> FLASH_ECR
            0x2302, // movs r3, #2 (ECR_EEPROM_ER)
            0x6013, // str r3, [r2, #0]
            0x4805, // ldr r0, [pc, #20] -> FLASH_CR
            0x6801, // ldr r1, [r0, #0]
            0x2240, // movs r2, #0x40 (CR_STRT)
            0x4311, // orrs r1, r2
            0x6001, // str r1, [r0, #0]
            0xe7fe, // b .
        ],
        &[RCC_BASE, FLASH_ECR, FLASH_CR, OPT_KEY1, OPT_KEY2],
    );
    verify_binary(Policy::App, APP_BASE, &allowed).unwrap();

    // Writing RCC_CR (+0x00) or RCC_APB1RSTR (+0x10) is forbidden in App.
    let rcc_cr_write = build_thumb_image(
        APP_BASE,
        None,
        &[0x4801, 0x2101, 0x6001, 0xe7fe],
        &[RCC_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &rcc_cr_write),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::Rcc,
            ..
        })
    ));

    // Writing FLASH_ACR (+0x00) is forbidden in App.
    let flash_acr_write = build_thumb_image(
        APP_BASE,
        None,
        &[0x4801, 0x2101, 0x6001, 0xe7fe],
        &[FLASH_CTRL_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &flash_acr_write),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            ..
        })
    ));

    // Unknown register store to FLASH_CR is also forbidden in Standalone.
    let standalone_unknown_flash_cr = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4801, 0x6101, 0xe7fe, 0x46c0],
        &[FLASH_CTRL_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &standalone_unknown_flash_cr),
        Err(AuditError::ForbiddenFlashCrOptionBits { .. })
    ));

    // ModifiedRegister derived from another register (FLASH_SR instead of FLASH_CR)
    // written into FLASH_CR must also be rejected in Standalone.
    let standalone_wrong_rmw_source = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4802, 0x68c1, 0x2201, 0x4311, 0x6101, 0xe7fe],
        &[FLASH_CTRL_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &standalone_wrong_rmw_source),
        Err(AuditError::ForbiddenFlashCrOptionBits { .. })
    ));

    let option_bytes = build_thumb_image(APP_BASE, None, &[0x4800, 0xe7fe], &[OPT_BYTES_BASE]);
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &option_bytes),
        Err(AuditError::ForbiddenOptionBytesConstant { .. })
    ));

    let optkeyr = build_thumb_image(APP_BASE, None, &[0x4800, 0xe7fe], &[FLASH_OPTKEYR]);
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &optkeyr),
        Err(AuditError::ForbiddenOptKeyRegConstant { .. })
    ));

    // FLASH_CR.PER (0x02) main-flash page erase is forbidden.
    let main_flash_per = build_thumb_image(
        APP_BASE,
        None,
        &[0x4801, 0x2102, 0x6101, 0xe7fe],
        &[FLASH_CTRL_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &main_flash_per),
        Err(AuditError::ForbiddenAppFlashCrWrite { .. })
    ));

    // FLASH_CR Option Byte bits (0x30) are forbidden.
    let flash_cr_opt = build_thumb_image(
        APP_BASE,
        None,
        &[0x4801, 0x2130, 0x6101, 0xe7fe],
        &[FLASH_CTRL_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &flash_cr_opt),
        Err(AuditError::ForbiddenFlashCrOptionBits { .. })
    ));

    // Unknown register store to FLASH_CR is forbidden.
    let flash_cr_unknown = build_thumb_image(
        APP_BASE,
        None,
        &[0x4801, 0x6101, 0xe7fe, 0x46c0],
        &[FLASH_CTRL_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &flash_cr_unknown),
        Err(AuditError::ForbiddenAppFlashCrWrite { .. })
    ));

    // FLASH_ECR.BPG (0x01, main-flash byte program) is forbidden.
    let ecr_main_bpg = build_thumb_image(
        APP_BASE,
        None,
        &[0x4801, 0x2101, 0x6001, 0xe7fe],
        &[FLASH_ECR],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &ecr_main_bpg),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            ..
        })
    ));

    // Set PC5 through GPIOC_BSRR.
    let pc5 = build_thumb_image(
        APP_BASE,
        None,
        &[0x4801, 0x2120, 0x6181, 0xe7fe],
        &[GPIOC_BASE],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &pc5),
        Err(AuditError::ForbiddenAppGpiocBsrrWrite { .. })
    ));

    // Clear the PD5 mode bits, which would disable SWDIO.
    let swd = build_thumb_image(
        APP_BASE,
        None,
        &[0x4802, 0x6801, 0x4a02, 0x4391, 0x6001, 0xe7fe],
        &[GPIOD_BASE, 0x0000_0c00],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &swd),
        Err(AuditError::ForbiddenSwdReadModifyWrite {
            pin_name: "PD5 (SWDIO)",
            ..
        })
    ));
}

#[test]
fn iomux_and_opt_keys_enforced_across_policies() {
    // IOMUX constants and stores are forbidden in BOTH Standalone and App policies.
    let iomux_const = build_thumb_image(FLASH_BASE, None, &[0x4800, 0xe7fe], &[IOMUX_BASE]);
    for policy in [Policy::Standalone, Policy::App] {
        assert_eq!(
            verify_binary(policy, FLASH_BASE, &iomux_const),
            Err(AuditError::ForbiddenAppPeripheralConstant {
                peripheral: AppPeripheral::Iomux,
                addr: FLASH_BASE + 20,
                value: IOMUX_BASE,
            })
        );
    }

    let iomux_store = build_thumb_image(
        FLASH_BASE,
        None,
        &[0x4802, 0x3010, 0x2101, 0x6001, 0xe7fe, 0x46c0],
        &[IOMUX_BASE - 0x10],
    );
    for policy in [Policy::Standalone, Policy::App] {
        assert!(matches!(
            verify_binary(policy, FLASH_BASE, &iomux_store),
            Err(AuditError::ForbiddenAppPeripheralWrite {
                peripheral: AppPeripheral::Iomux,
                addr: IOMUX_BASE,
                ..
            })
        ));
    }

    assert_eq!(AppPeripheral::Syscfg.to_string(), "SYSCFG");
    assert_eq!(AppPeripheral::Iomux.to_string(), "IOMUX");

    // EEPROM and main flash share the same key literals. Audit access to the target registers.
    for key in [OPT_KEY1, OPT_KEY2] {
        let img = build_thumb_image(FLASH_BASE, None, &[0x4800, 0xe7fe], &[key]);
        verify_binary(Policy::Standalone, FLASH_BASE, &img)
            .expect("standalone loader must be allowed to hold HK32 flash unlock keys");
        verify_binary(
            Policy::App,
            APP_BASE,
            &build_thumb_image(APP_BASE, Some(APP_MARKER), &[0x4800, 0xe7fe], &[key]),
        )
        .unwrap();
    }

    // STM32F4 option-byte keys are forbidden in both policies.
    for key in [STM32F4_OPT_KEY1, STM32F4_OPT_KEY2] {
        assert!(matches!(
            verify_binary(Policy::Standalone, FLASH_BASE, &build_thumb_image(FLASH_BASE, None, &[0x4800, 0xe7fe], &[key])),
            Err(AuditError::ForbiddenOptUnlockKeyConstant { value, .. }) if value == key
        ));
        assert!(matches!(
            verify_binary(Policy::App, APP_BASE, &build_thumb_image(APP_BASE, Some(APP_MARKER), &[0x4800, 0xe7fe], &[key])),
            Err(AuditError::ForbiddenOptUnlockKeyConstant { value, .. }) if value == key
        ));
    }
}

#[test]
fn helper_call_ignores_non_mmio_sentinel_but_keeps_mmio_and_real_stores_checked() {
    // `movs r2, #0; mvns r0, r2; bl +0; b .` simulates an outlined tail block receiving `0xffff_ffff`.
    let sentinel_bl = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x2200, 0x43d0, 0xf000, 0xf800, 0xe7fe],
        &[],
    );
    verify_binary(Policy::App, APP_BASE, &sentinel_bl).unwrap();

    // Synthesize `FLASH_OPTKEYR` (`FLASH_OPTKEYR - 8 + 8`) so Pass 2 literal scan does not mask Pass 3.
    let mut optkey_insns = [ldr_lit(0, 0), 0x3008, 0xf000, 0xf800, 0xe7fe];
    patch_literal_refs(
        &mut optkey_insns,
        CODE_OFFSET,
        CODE_OFFSET + 12,
        &[(0, 0, 0)],
    );
    let optkey_bl = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &optkey_insns,
        &[FLASH_OPTKEYR - 8],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &optkey_bl),
        Err(AuditError::ForbiddenOptKeyRegWrite {
            addr: FLASH_OPTKEYR,
            ..
        })
    ));

    // A real `str` to `0xffff_ffff` must still be rejected as an address overflow.
    let real_store = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x2200, 0x43d0, str_imm(2, 0, 0), 0xe7fe],
        &[],
    );
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &real_store),
        Err(AuditError::StoreAddressOverflow {
            addr: u32::MAX,
            width: 4,
            ..
        })
    ));
}

#[test]
fn verifies_real_built_firmware_binaries_if_present() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.parent().and_then(|p| p.parent()).unwrap();
    let target = std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());
    let dir = root.join(target).join("thumbv6m-none-eabi/release");
    let paths = ["lcm-bootloader.bin", "lcm-app.bin"].map(|name| dir.join(name));
    if paths.iter().all(|p| p.is_file()) {
        let [loader, app] = paths.map(|path| std::fs::read(path).unwrap());
        verify_binary(Policy::Standalone, FLASH_BASE, &loader).unwrap();
        verify_binary(Policy::App, APP_BASE, &app).unwrap();
    }
}

fn encode_bl(pc: u32, target: u32) -> (u16, u16) {
    let off = i64::from(target) - (i64::from(pc) + 4);
    assert_eq!(off % 2, 0);
    let raw = i32::try_from(off).unwrap().cast_unsigned();
    let s = (raw >> 24) & 1;
    let i1 = (raw >> 23) & 1;
    let i2 = (raw >> 22) & 1;
    let j1 = (!(i1 ^ s)) & 1;
    let j2 = (!(i2 ^ s)) & 1;
    let imm10 = (raw >> 12) & 0x03ff;
    let imm11 = (raw >> 1) & 0x07ff;
    let hw1 = 0xf000u16 | ((s as u16) << 10) | (imm10 as u16);
    let hw2 = 0xd000u16 | ((j1 as u16) << 13) | ((j2 as u16) << 11) | (imm11 as u16);
    (hw1, hw2)
}

#[test]
fn thumb_padding_must_not_create_a_branch_into_an_eeprom_write() {
    // The app linker fills gaps with UDF #0. LLD's default 0xd4d4 is a
    // real BMI: at offset 86 it jumps to the literal load at offset 2,
    // skipping the assignment to r7. The auditor must honor that edge.
    let image = |value, padding| {
        let mut code = [0x46c0; 44]; // NOPs up to the aligned literal pool
        code[0] = movs_imm(7, value);
        code[1] = ldr_lit(3, 21); // aligned PC + 84 = offset 88
        code[2] = str_imm(7, 3, 0);
        code[3] = 0x4770; // bx lr
        code[43] = padding;
        build_thumb_image(APP_BASE, Some(APP_MARKER), &code, &[FLASH_ECR])
    };
    let udf = 0xde00;
    verify_binary(Policy::App, APP_BASE, &image(0, udf)).unwrap();
    for rejected in [image(0, 0xd4d4), image(1, udf)] {
        assert!(matches!(
            verify_binary(Policy::App, APP_BASE, &rejected),
            Err(AuditError::ForbiddenAppPeripheralWrite {
                peripheral: AppPeripheral::FlashCtrl,
                addr: FLASH_ECR,
                ..
            })
        ));
    }
}

#[test]
fn bl_preserves_proven_callee_saved_constants_and_rejects_rogue_callees() {
    // Caller pattern matching LLVM hoisting `movs r4, #0` across `bl callee`:
    //   [0] movs r4, #0
    //   [1..=2] bl callee
    //   [3] ldr r3, =FLASH_ECR
    //   [4] str r4, [r3, #0]
    //   [5] b .
    //   [6..] callee
    let build_caller_with_callee = |callee: &[u16], extra_pool: &[u32]| -> Vec<u8> {
        let bl_pc = APP_BASE + u32::try_from(CODE_OFFSET + 2).unwrap();
        let callee_addr = APP_BASE + u32::try_from(CODE_OFFSET + 12).unwrap();
        let (bl1, bl2) = encode_bl(bl_pc, callee_addr);
        let mut insns = vec![
            movs_imm(4, 0),
            bl1,
            bl2,
            0u16, // patched to ldr r3, =FLASH_ECR
            str_imm(4, 3, 0),
            0xe7fe, // b .
        ];
        insns.extend_from_slice(callee);
        let pool_off = (CODE_OFFSET + insns.len() * 2 + 3) & !3;
        let pc = APP_BASE + u32::try_from(CODE_OFFSET + 6).unwrap();
        let pool_addr = APP_BASE + u32::try_from(pool_off).unwrap();
        let imm_words = u16::try_from((pool_addr - ((pc + 4) & !3)) / 4).unwrap();
        insns[3] = ldr_lit(3, imm_words);
        let mut pool = vec![FLASH_ECR];
        pool.extend_from_slice(extra_pool);
        build_thumb_image(APP_BASE, Some(APP_MARKER), &insns, &pool)
    };

    // 1. Safe callee using `push {r4, r7, lr}; add r7, sp, #4; movs r4, #9; pop {r4, r7, pc}`:
    //    `r4` is provably saved and restored with an intact stack frame -> allowed.
    let safe_push_pop = build_caller_with_callee(
        &[
            0xb590, // push {r4, r7, lr}
            0xaf01, // add r7, sp, #4
            movs_imm(4, 9),
            0xbd90, // pop {r4, r7, pc}
        ],
        &[],
    );
    verify_binary(Policy::App, APP_BASE, &safe_push_pop)
        .expect("verified push/pop callee must preserve r4 across BL");

    // 2. Safe leaf callee that never touches `r4` (`movs r0, #1; bx lr`) -> allowed.
    let safe_leaf = build_caller_with_callee(&[movs_imm(0, 1), 0x4770], &[]);
    verify_binary(Policy::App, APP_BASE, &safe_leaf)
        .expect("leaf callee untouched r4 must be preserved across BL");

    // 3. Rogue callee clobbers `r4` without saving (`movs r4, #0x40; bx lr`) -> rejected!
    let rogue_clobber = build_caller_with_callee(&[movs_imm(4, 0x40), 0x4770], &[]);
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &rogue_clobber),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            addr: FLASH_ECR,
            ..
        })
    ));

    // 4. Rogue callee overwrites its own saved `r4` slot (`push {r4, lr}; str r0, [sp, #0]; pop {r4, pc}`) -> rejected!
    let rogue_stack_tamper = build_caller_with_callee(&[0xb510, 0x9000, 0xbd10], &[]);
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &rogue_stack_tamper),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            addr: FLASH_ECR,
            ..
        })
    ));

    // 5. Rogue callee stores through an unknown pointer before `pop {r4, pc}` -> rejected!
    let rogue_unknown_store = build_caller_with_callee(&[0xb510, str_imm(0, 1, 0), 0xbd10], &[]);
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &rogue_unknown_store),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            addr: FLASH_ECR,
            ..
        })
    ));

    // 6. Rogue callee mismatches push/pop masks (`push {r4, lr}; pop {r5, pc}`) -> rejected!
    let rogue_mismatch = build_caller_with_callee(&[0xb510, 0xbd20], &[]);
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &rogue_mismatch),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            addr: FLASH_ECR,
            ..
        })
    ));

    // 7. Join point right after `bl` (`beq +4; movs r4, #0; bl safe_leaf; str r4, [FLASH_ECR]`):
    //    the conditional branch merges at `ldr r3, =FLASH_ECR`, resetting `r4` to Unknown -> rejected!
    let bl_pc = APP_BASE + u32::try_from(CODE_OFFSET + 4).unwrap();
    let callee_addr = APP_BASE + u32::try_from(CODE_OFFSET + 14).unwrap();
    let (bl1, bl2) = encode_bl(bl_pc, callee_addr);
    let mut join_insns = vec![
        0xd002, // beq +8 (lands at index 4, right after BL!)
        movs_imm(4, 0),
        bl1,
        bl2,
        0u16, // index 4: ldr r3, =FLASH_ECR
        str_imm(4, 3, 0),
        0xe7fe, // b .
        movs_imm(0, 1),
        0x4770, // bx lr
    ];
    let pool_off = (CODE_OFFSET + join_insns.len() * 2 + 3) & !3;
    let pc = APP_BASE + u32::try_from(CODE_OFFSET + 8).unwrap();
    let pool_addr = APP_BASE + u32::try_from(pool_off).unwrap();
    let imm_words = u16::try_from((pool_addr - ((pc + 4) & !3)) / 4).unwrap();
    join_insns[4] = ldr_lit(3, imm_words);
    let join_img = build_thumb_image(APP_BASE, Some(APP_MARKER), &join_insns, &[FLASH_ECR]);
    assert!(matches!(
        verify_binary(Policy::App, APP_BASE, &join_img),
        Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            addr: FLASH_ECR,
            ..
        })
    ));
}

#[test]
fn fwbl_helper_before_reset_and_shim_reset_in_vectors_are_audited() {
    // 1. FWBL image whose `entry_pc` skips past a helper at offset 16 writing 0 to GPIOB_MODER.
    //    `detect_code_start` must scan from offset 16 (right after the 16-byte header) and reject it.
    let helper_off = 16usize;
    let reset_off = 28usize; // after 4 insns (8 B) + 4 B literal pool
    let bl_base = lcm_protocol::update::BL_BASE;
    let mut bl_img = vec![0u8; 44];
    bl_img[0..4].copy_from_slice(b"FWBL");
    bl_img[4..8].copy_from_slice(&(bl_base + reset_off as u32 + 1).to_le_bytes());
    let bl_len = bl_img.len() as u16;
    bl_img[8..10].copy_from_slice(&bl_len.to_le_bytes());
    bl_img[10] = 1;
    bl_img[11] = 16;
    // Helper at 16: ldr r0, [pc, #4] (24); movs r1, #0; str r1, [r0, #0]; bx lr
    let pool_off = 24usize;
    let helper: [u16; 4] = [ldr_lit(0, 1), movs_imm(1, 0), str_imm(1, 0, 0), 0x4770];
    for (i, insn) in helper.iter().enumerate() {
        bl_img[helper_off + i * 2..helper_off + i * 2 + 2].copy_from_slice(&insn.to_le_bytes());
    }
    bl_img[pool_off..pool_off + 4].copy_from_slice(&(GPIOB_BASE + GPIO_MODER).to_le_bytes());
    // Reset at 28: bl helper; b .
    let (bl1, bl2) = encode_bl(bl_base + reset_off as u32, bl_base + helper_off as u32);
    bl_img[reset_off..reset_off + 2].copy_from_slice(&bl1.to_le_bytes());
    bl_img[reset_off + 2..reset_off + 4].copy_from_slice(&bl2.to_le_bytes());
    bl_img[reset_off + 4..reset_off + 6].copy_from_slice(&0xe7feu16.to_le_bytes());
    assert!(matches!(
        verify_binary(Policy::Standalone, bl_base, &bl_img),
        Err(AuditError::ForbiddenSwdWrite {
            pin_name: "PB5 (SWCLK)",
            register: GpioRegister::Moder,
            ..
        })
    ));

    // 2. Shim-marked image whose reset vector points into the vector table before offset 72.
    let mut shim_img = vec![0xffu8; 128];
    shim_img[0..4].copy_from_slice(&0x2000_0800u32.to_le_bytes());
    shim_img[4..8].copy_from_slice(&(FLASH_BASE + 8 + 1).to_le_bytes()); // target inside vectors
    // Store GPIOB_MODER = 0 at offset 8 before the PVSHM004 marker at offset 64.
    let evil: [u16; 4] = [ldr_lit(0, 1), movs_imm(1, 0), str_imm(1, 0, 0), 0xe7fe];
    for (i, insn) in evil.iter().enumerate() {
        shim_img[8 + i * 2..8 + i * 2 + 2].copy_from_slice(&insn.to_le_bytes());
    }
    shim_img[16..20].copy_from_slice(&(GPIOB_BASE + GPIO_MODER).to_le_bytes());
    shim_img[64..72].copy_from_slice(lcm_protocol::update::SHIM_MARKER);
    assert!(matches!(
        verify_binary(Policy::Standalone, FLASH_BASE, &shim_img),
        Err(AuditError::ForbiddenSwdWrite {
            pin_name: "PB5 (SWCLK)",
            register: GpioRegister::Moder,
            ..
        })
    ));
}

#[cfg(not(target_arch = "arm"))]
#[path = "audit_tests/properties.rs"]
mod properties;
