use super::*;

/// Pass 3: walk each basic block tracking constants and RMW bitmasks,
/// rejecting any store or helper call that violates `policy`.
pub(super) fn scan_thumb_blocks(
    policy: Policy,
    image: &Image<'_>,
    map: &ImageMap,
) -> Result<(), AuditError> {
    let mut regs = RegFile::new();
    let mut callee_cache = std::collections::HashMap::<u32, CalleeSummary>::new();
    let mut off = image.code_start;

    while off + 2 <= image.code_end {
        if map.is_pool[off] {
            regs.clear_all();
            off += 2;
            continue;
        }
        if map.is_block[off] {
            regs.clear_all();
        }
        let pc = image.offset_to_addr(off);
        let (insn, len) = image.decode_at(off);
        step_insn(policy, image, map, pc, insn, &mut regs, &mut callee_cache)?;
        off += len;
    }

    Ok(())
}

fn step_insn(
    policy: Policy,
    image: &Image<'_>,
    map: &ImageMap,
    pc: u32,
    insn: Insn,
    regs: &mut RegFile,
    callee_cache: &mut std::collections::HashMap<u32, CalleeSummary>,
) -> Result<(), AuditError> {
    match insn {
        Insn::MovImm { .. }
        | Insn::AddSubImm { .. }
        | Insn::AddSubReg { .. }
        | Insn::ShiftImm { .. }
        | Insn::AluReg { .. }
        | Insn::AddHigh { .. }
        | Insn::MovHigh { .. }
        | Insn::Extend { .. }
        | Insn::Adr { .. } => {
            let _written = step_pure_alu(insn, regs);
        }
        Insn::AddSpImm { rd } | Insn::LdrSp { rt: rd } => regs.set(rd, KnownValue::Unknown),
        Insn::StrSp { .. }
        | Insn::AddSubSpImm { .. }
        | Insn::Push { .. }
        | Insn::BranchCond { .. }
        | Insn::NoRegWrite
        | Insn::Other => {}
        Insn::LdrLiteral { rt, pool_addr } => {
            let value = image
                .addr_to_offset(pool_addr, 4)
                .and_then(|off| image.read_u32_le(off))
                .map_or(KnownValue::Unknown, KnownValue::Constant);
            regs.set(rt, value);
        }
        Insn::LdrReg { rt, rn, rm, .. } => {
            let value = eval_add_sub(regs.get(rn), regs.get(rm), false)
                .as_const()
                .map_or(KnownValue::Unknown, KnownValue::from_load);
            regs.set(rt, value);
        }
        Insn::StrReg { rt, rn, rm, width } => {
            if let Some(addr) = eval_add_sub(regs.get(rn), regs.get(rm), false).as_const() {
                check_store(policy, pc, addr, width.bytes(), regs.get(rt))?;
            }
        }
        Insn::LdrImm { rt, rn, offset, .. } => {
            let value = regs.get(rn).as_const().map_or(KnownValue::Unknown, |a| {
                KnownValue::from_load(a.wrapping_add(offset))
            });
            regs.set(rt, value);
        }
        Insn::StrImm {
            rt,
            rn,
            offset,
            width,
        } => {
            if let Some(addr) = regs.get(rn).as_const().map(|a| a.wrapping_add(offset)) {
                check_store(policy, pc, addr, width.bytes(), regs.get(rt))?;
            }
        }
        Insn::Pop {
            regs: pop_regs,
            pop_pc,
        } => {
            regs.clear_low(pop_regs);
            if pop_pc {
                regs.clear_all();
            }
        }
        Insn::Ldmia {
            rn,
            regs: load_regs,
        } => step_ldmia(regs, rn, load_regs),
        Insn::Stmia {
            rn,
            regs: store_regs,
        } => step_stmia(policy, pc, regs, rn, store_regs)?,
        Insn::BranchLink { target } => {
            check_helper_call(policy, pc, regs)?;
            let preserved = target.map_or(CalleeSavedSet::EMPTY, |addr| {
                prove_callee_summary(image, map, addr, 0, callee_cache).preserved
            });
            regs.keep_only_callee_saved(preserved);
        }
        Insn::BranchExchange {
            kind: CallKind::Link,
            ..
        } => {
            check_helper_call(policy, pc, regs)?;
            // No callee summary can be proved for an indirect target.
            regs.clear_all();
        }
        Insn::BranchExchange {
            kind: CallKind::Tail,
            ..
        }
        | Insn::Branch { .. } => regs.clear_all(),
    }
    Ok(())
}

pub(super) fn step_ldmia(regs: &mut RegFile, rn: Reg, load_regs: LowRegList) {
    regs.clear_low(load_regs);
    if !load_regs.contains(rn) {
        let next = regs.get(rn).as_const().map_or(KnownValue::Unknown, |a| {
            KnownValue::Constant(a.wrapping_add(load_regs.count() * 4))
        });
        regs.set(rn, next);
    }
}

fn step_stmia(
    policy: Policy,
    pc: u32,
    regs: &mut RegFile,
    rn: Reg,
    store_regs: LowRegList,
) -> Result<(), AuditError> {
    let mut cur = regs.get(rn).as_const();
    for reg in store_regs.iter() {
        if let Some(addr) = cur {
            check_store(policy, pc, addr, 4, regs.get(reg))?;
            cur = Some(addr.wrapping_add(4));
        }
    }
    regs.set(rn, cur.map_or(KnownValue::Unknown, KnownValue::Constant));
    Ok(())
}

/// Inspect common register-write helper conventions when `r0` holds a known
/// MMIO address:
/// - `write_reg(addr, value)` -> `r0 = addr, r1 = value`
/// - `update_field(addr, mask, value)` -> `r0 = addr, r1 = mask, r2 = value`
fn is_helper_mmio_addr(addr: u32) -> bool {
    let Some(end) = addr.checked_add(4) else {
        return false;
    };
    overlaps_u32(addr, end, OPT_BYTES_BASE, OPT_BYTES_END)
        || overlaps_u32(addr, end, PERIPH_START, MMIO_PERIPHERAL_END)
        || overlaps_u32(addr, end, PPB_BASE, PPB_END)
}

fn check_helper_call(policy: Policy, pc: u32, regs: &RegFile) -> Result<(), AuditError> {
    if let Some(addr) = regs.get(Reg::R0).as_const()
        && is_helper_mmio_addr(addr)
    {
        let val = match (regs.get(Reg::R1).as_const(), regs.get(Reg::R2).as_const()) {
            (Some(mask), Some(value)) => KnownValue::ModifiedRegister(ModifiedRegister {
                source_addr: addr,
                modified_bits: mask | value,
                forced_ones: value,
            }),
            (Some(value), None) => KnownValue::Constant(value),
            _ => KnownValue::Unknown,
        };
        check_store(policy, pc, addr, 4, val)?;
    }
    Ok(())
}

fn check_store(
    policy: Policy,
    pc: u32,
    addr: u32,
    width: u32,
    val: KnownValue,
) -> Result<(), AuditError> {
    let end = addr
        .checked_add(width)
        .ok_or(AuditError::StoreAddressOverflow { pc, addr, width })?;

    // Option Bytes, FLASH_OPTKEYR, and IOMUX are forbidden in every firmware image.
    if overlaps_u32(addr, end, OPT_BYTES_BASE, OPT_BYTES_END) {
        return Err(AuditError::ForbiddenOptionBytesWrite { pc, addr });
    }
    if overlaps_u32(addr, end, FLASH_OPTKEYR, FLASH_OPTKEYR + 4) {
        return Err(AuditError::ForbiddenOptKeyRegWrite { pc, addr });
    }
    if overlaps_u32(addr, end, IOMUX_BASE, IOMUX_END) {
        return Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::Iomux,
            pc,
            addr,
        });
    }

    // FLASH_CR policy:
    // - Standalone: forbid Option Byte control bits; allow main-flash programming.
    // - App: allow only known writes/RMWs restricted to CR_STRT | CR_LOCK
    //   (needed by data EEPROM); forbid PG, PER, Option Byte bits, and unknown writes.
    if overlaps_u32(addr, end, FLASH_CR, FLASH_CR + 4) {
        if width != 4 {
            return Err(match policy {
                Policy::Standalone => AuditError::ForbiddenFlashCrOptionBits {
                    pc,
                    bits: FlashCrOptionBits::all(),
                },
                Policy::App => AuditError::ForbiddenAppFlashCrWrite { pc, addr },
            });
        }
        match policy {
            Policy::Standalone => {
                let offending_raw = match val {
                    KnownValue::Constant(v) => v,
                    KnownValue::ModifiedRegister(rmw) if rmw.source_addr == FLASH_CR => {
                        rmw.forced_ones
                    }
                    KnownValue::ModifiedRegister(_) | KnownValue::Unknown => {
                        return Err(AuditError::ForbiddenFlashCrOptionBits {
                            pc,
                            bits: FlashCrOptionBits::all(),
                        });
                    }
                };
                let bits = FlashCrOptionBits::from_bits_truncate(offending_raw);
                if !bits.is_empty() {
                    return Err(AuditError::ForbiddenFlashCrOptionBits { pc, bits });
                }
            }
            Policy::App => match val {
                KnownValue::Constant(v) => {
                    let bits = FlashCrOptionBits::from_bits_truncate(v);
                    if !bits.is_empty() {
                        return Err(AuditError::ForbiddenFlashCrOptionBits { pc, bits });
                    }
                    if !check_allowed_bits(
                        KnownValue::Constant(v),
                        FLASH_CR,
                        APP_ALLOWED_FLASH_CR_BITS,
                    ) {
                        return Err(AuditError::ForbiddenAppFlashCrWrite { pc, addr });
                    }
                }
                KnownValue::ModifiedRegister(rmw) => {
                    let bits = FlashCrOptionBits::from_bits_truncate(rmw.forced_ones);
                    if !bits.is_empty() {
                        return Err(AuditError::ForbiddenFlashCrOptionBits { pc, bits });
                    }
                    if !check_allowed_bits(
                        KnownValue::ModifiedRegister(rmw),
                        FLASH_CR,
                        APP_ALLOWED_FLASH_CR_BITS,
                    ) {
                        return Err(AuditError::ForbiddenAppFlashCrWrite { pc, addr });
                    }
                }
                KnownValue::Unknown => {
                    return Err(AuditError::ForbiddenAppFlashCrWrite { pc, addr });
                }
            },
        }
    }

    match policy {
        Policy::Standalone => check_standalone_gpio_store(pc, addr, end, val),
        Policy::App => check_app_store(pc, addr, end, val),
    }
}

fn check_allowed_bits(value: KnownValue, register: u32, allowed_bits: u32) -> bool {
    match value {
        KnownValue::Constant(bits) => (bits & !allowed_bits) == 0,
        KnownValue::ModifiedRegister(rmw) => {
            rmw.source_addr == register && (rmw.modified_bits & !allowed_bits) == 0
        }
        KnownValue::Unknown => false,
    }
}

fn check_app_store(pc: u32, addr: u32, end: u32, val: KnownValue) -> Result<(), AuditError> {
    check_standalone_gpio_store(pc, addr, end, val)?;
    if end > addr && end - addr != 4 && GpioAddress::from_addr(addr).port == Some(GpioPort::C) {
        for (offset, odr) in [(0x14, true), (0x18, false)] {
            let protected = GpioPort::C.base() + offset;
            if overlaps_u32(addr, end, protected, protected + 4) {
                return Err(if odr {
                    AuditError::ForbiddenAppGpiocOdrWrite { pc, addr }
                } else {
                    AuditError::ForbiddenAppGpiocBsrrWrite { pc, addr }
                });
            }
        }
    }
    if overlaps_u32(addr, end, FLASH_CTRL_BASE, FLASH_CTRL_END) {
        let allowed_reg = addr == FLASH_KEYR
            || addr == FLASH_SR
            || addr == FLASH_CR
            || addr == FLASH_AR
            || addr == FLASH_ECR;
        if !allowed_reg || end != addr + 4 {
            return Err(AuditError::ForbiddenAppPeripheralWrite {
                peripheral: AppPeripheral::FlashCtrl,
                pc,
                addr,
            });
        }
    }
    if overlaps_u32(addr, end, FLASH_ECR, FLASH_ECR + 4)
        && !check_allowed_bits(val, FLASH_ECR, APP_ALLOWED_FLASH_ECR_BITS)
    {
        return Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::FlashCtrl,
            pc,
            addr,
        });
    }
    if overlaps_u32(addr, end, RCC_BASE, RCC_END)
        && ((addr != RCC_AHBENR && addr != RCC_APB2ENR) || end != addr + 4)
    {
        return Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::Rcc,
            pc,
            addr,
        });
    }
    if overlaps_u32(addr, end, SYSCFG_BASE, SYSCFG_END) {
        return Err(AuditError::ForbiddenAppPeripheralWrite {
            peripheral: AppPeripheral::Syscfg,
            pc,
            addr,
        });
    }
    if overlaps_u32(addr, end, IWDG_BASE, IWDG_END)
        && (addr != IWDG_KR || val != KnownValue::Constant(IWDG_KEY_RELOAD))
    {
        return Err(AuditError::ForbiddenAppIwdgWrite { pc, addr });
    }
    if overlaps_u32(addr, end, GPIO_BASE, GPIO_END) {
        let gpio = GpioAddress::from_addr(addr);
        if gpio.register.is_some_and(GpioRegister::is_configuration) {
            return Err(AuditError::ForbiddenAppGpioConfigWrite { pc, addr });
        }
        if gpio.port == Some(GpioPort::C) {
            match gpio.register {
                Some(GpioRegister::Odr) => {
                    return Err(AuditError::ForbiddenAppGpiocOdrWrite { pc, addr });
                }
                Some(GpioRegister::Bsrr) => match val {
                    KnownValue::Constant(v) if (v & CHARGER_ENABLE_PIN.bit()) == 0 => {}
                    _ => return Err(AuditError::ForbiddenAppGpiocBsrrWrite { pc, addr }),
                },
                _ => {}
            }
        }
    }
    Ok(())
}

/// Protected SWD debug pins on one GPIO port for [`Policy::Standalone`].
struct ProtectedSwdPins {
    label: &'static str,
    mode_mask: u32,
    mode_alternate_function: u32,
    output_type_mask: u32,
    afr_register: GpioRegister,
    afr_mask: u32,
}

const HK32_PB5_SWCLK: ProtectedSwdPins = ProtectedSwdPins {
    label: "PB5 (SWCLK)",
    mode_mask: HK32_SWD_MOD_MASK,
    mode_alternate_function: HK32_SWD_MODER_AF,
    output_type_mask: HK32_SWD_OTYPE_MASK,
    afr_register: GpioRegister::AfrL,
    afr_mask: HK32_SWD_AFRL_MASK,
};

const HK32_PD5_SWDIO: ProtectedSwdPins = ProtectedSwdPins {
    label: "PD5 (SWDIO)",
    mode_mask: HK32_SWD_MOD_MASK,
    mode_alternate_function: HK32_SWD_MODER_AF,
    output_type_mask: HK32_SWD_OTYPE_MASK,
    afr_register: GpioRegister::AfrL,
    afr_mask: HK32_SWD_AFRL_MASK,
};

const STM32_PA13_PA14_SWD: ProtectedSwdPins = ProtectedSwdPins {
    label: "PA13/PA14 (SWD)",
    mode_mask: SWD_MOD_MASK,
    mode_alternate_function: SWD_MODER_AF,
    output_type_mask: SWD_OTYPE_MASK,
    afr_register: GpioRegister::AfrH,
    afr_mask: SWD_AFRH_MASK,
};

fn check_standalone_gpio_store(
    pc: u32,
    addr: u32,
    end: u32,
    val: KnownValue,
) -> Result<(), AuditError> {
    if !overlaps_u32(addr, end, GPIO_BASE, GPIO_END) {
        return Ok(());
    }
    let gpio = GpioAddress::from_addr(addr);
    if end - addr != 4
        && let Some(port) = gpio.port
    {
        for (offset, register) in [
            (0x00, GpioRegister::Moder),
            (0x04, GpioRegister::Otyper),
            (0x08, GpioRegister::Ospeedr),
            (0x0c, GpioRegister::Pupdr),
            (0x20, GpioRegister::AfrL),
            (0x24, GpioRegister::AfrH),
        ] {
            let protected = port.base() + offset;
            if overlaps_u32(addr, end, protected, protected + 4) {
                return Err(AuditError::ForbiddenSwdWrite {
                    pc,
                    pin_name: "partial GPIO configuration write",
                    register,
                    value: val.as_const().unwrap_or_default(),
                });
            }
        }
    }
    let (Some(port), Some(register)) = (gpio.port, gpio.register) else {
        return Ok(());
    };
    let pins = match port {
        GpioPort::A => &STM32_PA13_PA14_SWD,
        GpioPort::B => &HK32_PB5_SWCLK,
        GpioPort::D => &HK32_PD5_SWDIO,
        GpioPort::C => return Ok(()),
    };
    check_swd_register(pc, addr, register, val, pins)
}

/// Ensure a write to one GPIO configuration register keeps `pins` in their
/// default SWD alternate-function state (`expected` under `mask`).
fn check_swd_register(
    pc: u32,
    addr: u32,
    register: GpioRegister,
    val: KnownValue,
    pins: &ProtectedSwdPins,
) -> Result<(), AuditError> {
    let (mask, expected) = match register {
        GpioRegister::Moder => (pins.mode_mask, pins.mode_alternate_function),
        GpioRegister::Ospeedr | GpioRegister::Pupdr => (pins.mode_mask, 0),
        GpioRegister::Otyper => (pins.output_type_mask, 0),
        reg if reg == pins.afr_register => (pins.afr_mask, 0),
        _ => return Ok(()),
    };

    match val {
        KnownValue::Constant(value) if (value & mask) != expected => {
            Err(AuditError::ForbiddenSwdWrite {
                pc,
                pin_name: pins.label,
                register,
                value,
            })
        }
        KnownValue::ModifiedRegister(rmw)
            if rmw.source_addr == addr && (rmw.modified_bits & mask) != 0 =>
        {
            Err(AuditError::ForbiddenSwdReadModifyWrite {
                pc,
                pin_name: pins.label,
                register,
            })
        }
        _ => Ok(()),
    }
}
