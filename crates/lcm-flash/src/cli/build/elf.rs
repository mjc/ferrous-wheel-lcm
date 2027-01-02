//! Check the linked firmware before turning it into a flash image.
use super::command_output;
use anyhow::{Context, Result, ensure};
use hk32f030m::{RAMCODE_MAX_LEN, SRAM_BASE, SRAM_END};
use std::{fs, path::Path, process::Command};

const ELF32_HEADER_SIZE: usize = 52;
const ELF32_E_PHOFF: usize = 28;
const ELF32_E_PHENTSIZE: usize = 42;
const ELF32_E_PHNUM: usize = 44;
const ELF32_PHDR_MIN_SIZE: usize = 32;
const ELF32_PHDR_P_TYPE: usize = 0;
const ELF32_PHDR_P_VADDR: usize = 8;
const ELF32_PHDR_P_PADDR: usize = 12;
const ELF32_PHDR_P_FILESZ: usize = 16;
const ELF32_PHDR_P_MEMSZ: usize = 20;

pub(super) fn audit(elf: &Path, flash: core::ops::Range<u32>) -> Result<usize> {
    let bytes = fs::read(elf).with_context(|| format!("read {}", elf.display()))?;
    verify_load_bounds(&bytes, elf, flash.start, flash.end)?;
    let sections = command_output(Command::new("arm-none-eabi-size").arg("-A").arg(elf))?;
    let ramcode = section_size(&sections, ".ramcode")?;
    ensure!(
        ramcode <= RAMCODE_MAX_LEN,
        "{} .ramcode is {ramcode} B (limit {RAMCODE_MAX_LEN} B)",
        elf.display()
    );
    for section in [".data", ".bss"] {
        let size = section_size(&sections, section)?;
        ensure!(
            size == 0,
            "{} {section} is {size} B (must be zero)",
            elf.display()
        );
    }
    let nm = command_output(Command::new("arm-none-eabi-nm").arg("-C").arg(elf))?;
    audit_symbols(&nm, elf)?;
    Ok(ramcode)
}

pub(super) fn verify_load_bounds(elf: &[u8], path: &Path, start: u32, end: u32) -> Result<()> {
    ensure!(
        elf.len() >= ELF32_HEADER_SIZE && &elf[..4] == b"\x7fELF" && elf[4] == 1 && elf[5] == 1,
        "{}: expected 32-bit little-endian ELF",
        path.display()
    );
    let u16at = |n: usize| -> Result<u16> {
        Ok(u16::from_le_bytes(
            elf.get(n..n + 2).context("truncated ELF")?.try_into()?,
        ))
    };
    let u32at = |n: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(
            elf.get(n..n + 4).context("truncated ELF")?.try_into()?,
        ))
    };
    let phoff = usize::try_from(u32at(ELF32_E_PHOFF)?)?;
    let entsize = usize::from(u16at(ELF32_E_PHENTSIZE)?);
    let count = usize::from(u16at(ELF32_E_PHNUM)?);
    ensure!(
        entsize >= ELF32_PHDR_MIN_SIZE && count > 0,
        "{}: invalid ELF program header table",
        path.display()
    );
    let mut loads = 0;
    for i in 0..count {
        let p = phoff
            .checked_add(i.checked_mul(entsize).context("ELF offset overflow")?)
            .context("ELF offset overflow")?;
        if u32at(p + ELF32_PHDR_P_TYPE)? != 1 {
            continue;
        }
        let vaddr = u32at(p + ELF32_PHDR_P_VADDR)?;
        let paddr = u32at(p + ELF32_PHDR_P_PADDR)?;
        let filesz = u32at(p + ELF32_PHDR_P_FILESZ)?;
        let memsz = u32at(p + ELF32_PHDR_P_MEMSZ)?;
        if filesz == 0 && memsz == 0 {
            continue;
        }
        loads += 1;
        if filesz > 0 {
            let e = paddr.checked_add(filesz).context("ELF LMA overflow")?;
            ensure!(
                paddr >= start && e <= end,
                "{}: PT_LOAD LMA {paddr:#010x}..{e:#010x} escapes {start:#010x}..{end:#010x}",
                path.display()
            );
        }
        if memsz > 0 {
            let e = vaddr.checked_add(memsz).context("ELF VMA overflow")?;
            let flash = vaddr >= start && e <= end;
            let sram = vaddr >= SRAM_BASE && e <= SRAM_END;
            ensure!(
                flash || sram,
                "{}: PT_LOAD VMA {vaddr:#010x}..{e:#010x} escapes flash and SRAM",
                path.display()
            );
        }
    }
    ensure!(
        loads > 0,
        "{}: no non-empty PT_LOAD segments",
        path.display()
    );
    Ok(())
}

fn section_size(output: &str, section: &str) -> Result<usize> {
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some(section) {
            return fields
                .next()
                .context("missing section size")?
                .parse()
                .context("invalid section size");
        }
    }
    Ok(0)
}

pub(super) fn audit_symbols(output: &str, elf: &Path) -> Result<()> {
    let mut reset = false;
    let mut defined = 0usize;
    for line in output.lines() {
        // Demangled Rust names can contain spaces, including before a forbidden tail.
        let Some((_, rest)) = line.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Some((_, symbol)) = rest.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let symbol = symbol.trim();
        if symbol.is_empty() {
            continue;
        }
        defined += 1;
        let normalized = normalize_symbol(symbol);
        let tail = normalized.rsplit("::").next().unwrap_or(normalized);
        reset |= tail == "Reset";
        let forbidden = [
            "u32_div_rem",
            "__aeabi_uidiv",
            "__aeabi_uidivmod",
            "__aeabi_idiv",
            "__aeabi_idivmod",
            "__aeabi_uldivmod",
            "__aeabi_ldivmod",
            "__aeabi_uread4",
            "__aeabi_uwrite4",
            "memcmp",
            "bcmp",
            "slice_index_fail",
            "panic",
            "panic_explicit",
            "panic_nounwind",
            "panic_bounds_check",
            "panic_fmt",
        ];
        ensure!(
            !normalized.contains("::panicking::")
                && !tail.starts_with("panic_const_")
                && !tail.starts_with("panic_nounwind")
                && !tail.starts_with("__aeabi_f")
                && !tail.starts_with("__aeabi_d")
                && !forbidden.contains(&tail),
            "{}: forbidden Cortex-M0 symbol {symbol}",
            elf.display()
        );
    }
    ensure!(
        defined > 0,
        "{}: arm-none-eabi-nm returned zero defined symbols",
        elf.display()
    );
    ensure!(
        reset,
        "{}: missing required Reset entry symbol",
        elf.display()
    );
    Ok(())
}

fn normalize_symbol(symbol: &str) -> &str {
    let mut normalized = symbol.trim();
    loop {
        let mut stripped = false;
        for marker in [".llvm.", ".constprop.", ".cold."] {
            if let Some((prefix, _)) = normalized.rsplit_once(marker) {
                normalized = prefix;
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    if let Some((prefix, hash)) = normalized.rsplit_once("::h")
        && hash.len() == 16
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return prefix;
    }
    normalized
}
