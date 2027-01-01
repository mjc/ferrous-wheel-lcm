use super::*;

/// Maximum number of 4-byte Cortex-M0 vector table slots (`16` system + `32` IRQs).
pub(super) const MAX_VECTOR_SLOTS: usize = VECTORS_LEN / 4;

/// Read-only view of a validated firmware image and its discovered code range.
pub(super) struct Image<'a> {
    base: u32,
    end: u32,
    pub(super) bytes: &'a [u8],
    pub(super) code_start: usize,
    pub(super) code_end: usize,
}

impl<'a> Image<'a> {
    pub(super) fn new(base: u32, bytes: &'a [u8]) -> Result<Self, AuditError> {
        if bytes.len() < 8 {
            return Err(AuditError::BinaryTooShort { len: bytes.len() });
        }
        let end = u32::try_from(bytes.len())
            .ok()
            .and_then(|len| base.checked_add(len))
            .ok_or(AuditError::AddressRangeOverflow {
                base,
                len: bytes.len(),
            })?;

        let code_start = detect_code_start(base, end, bytes);
        let code_end = trim_trailing_erased(bytes, code_start);
        Ok(Self {
            base,
            end,
            bytes,
            code_start,
            code_end,
        })
    }

    pub(super) fn read_u32_le(&self, off: usize) -> Option<u32> {
        LeReader::new(self.bytes.get(off..)?).read_u32().ok()
    }

    pub(super) fn offset_to_addr(&self, off: usize) -> u32 {
        self.base + u32::try_from(off).unwrap_or(0)
    }

    /// Convert a target address into an image offset if `[addr, addr + size)`
    /// lies completely within the loaded binary.
    pub(super) fn addr_to_offset(&self, addr: u32, size: u32) -> Option<usize> {
        let range_end = addr.checked_add(size)?;
        if addr < self.base || range_end > self.end {
            return None;
        }
        usize::try_from(addr - self.base).ok()
    }

    /// Convert a Thumb branch target address into an offset inside the code range.
    pub(super) fn code_addr_to_offset(&self, addr: u32) -> Option<usize> {
        let off = self.addr_to_offset(addr, 1)?;
        (off >= self.code_start && off < self.code_end).then_some(off)
    }

    pub(super) fn decode_at(&self, off: usize) -> (Insn, usize) {
        let slice = &self.bytes[off..self.code_end];
        thumb::decode(self.offset_to_addr(off), slice)
    }

    /// Yield the Thumb entry addresses (with bit 0 cleared) from vector slots `1..`
    /// or the single header `entry_pc` for `FWBL`/`FWB2` and `PVAPP004` images.
    pub(super) fn exception_targets(&self) -> Vec<u32> {
        if self.bytes.starts_with(lcm_protocol::update::APP_MARKER) {
            return vec![self.base + 8];
        }
        if self
            .bytes
            .starts_with(lcm_protocol::update::BL_SLOT_A_MAGIC)
            || self
                .bytes
                .starts_with(lcm_protocol::update::BL_SLOT_B_MAGIC)
        {
            return self
                .read_u32_le(4)
                .filter(|&v| v & 1 == 1)
                .map(|v| v & !1)
                .into_iter()
                .collect();
        }
        let shim_vlen = hk32f030m::SHIM_VECTORS_LEN;
        if self.bytes.get(shim_vlen..shim_vlen + 8)
            == Some(lcm_protocol::update::SHIM_MARKER.as_slice())
        {
            return exception_targets(&self.bytes[..shim_vlen]).collect();
        }
        exception_targets(self.bytes).collect()
    }
}

/// On Cortex-M0, vector slot 0 is the initial stack pointer; slots `1..` are
/// Thumb function addresses whose lowest bit (`& 1`) must be `1`.
fn exception_targets(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let count = (bytes.len() / 4).min(MAX_VECTOR_SLOTS);
    let mut reader = LeReader::new(bytes);
    let _ = reader.read_u32();
    (1..count)
        .filter_map(move |_| reader.read_u32().ok())
        .filter(|vec| vec & 1 == 1)
        .map(|vec| vec & !1)
}

/// Locate the earliest code offset for vectored, `PVAPP004`, or `FWBL`/`FWB2` images.
fn detect_code_start(base: u32, end: u32, bytes: &[u8]) -> usize {
    if bytes.starts_with(lcm_protocol::update::APP_MARKER) {
        return lcm_protocol::update::APP_CODE_OFFSET;
    }
    if bytes.starts_with(lcm_protocol::update::BL_SLOT_A_MAGIC)
        || bytes.starts_with(lcm_protocol::update::BL_SLOT_B_MAGIC)
    {
        return lcm_protocol::update::BL_HEADER_LEN;
    }
    let shim_vlen = hk32f030m::SHIM_VECTORS_LEN;
    if bytes.get(shim_vlen..shim_vlen + 8) == Some(lcm_protocol::update::SHIM_MARKER.as_slice()) {
        let earliest = exception_targets(&bytes[..shim_vlen])
            .filter(|&target| target >= base + 8 && target < end)
            .filter_map(|target| usize::try_from(target - base).ok())
            .min();
        return match earliest {
            Some(off) if off < shim_vlen + 8 => off & !1,
            _ => shim_vlen + 8,
        };
    }
    let earliest = exception_targets(bytes)
        .filter(|&target| target >= base + 8 && target < end)
        .filter_map(|target| usize::try_from(target - base).ok())
        .min();
    earliest.map_or(8, |off| off & !1)
}

/// Ignore trailing erased flash padding (`0xFF`), keeping an even halfword length.
fn trim_trailing_erased(bytes: &[u8], min_len: usize) -> usize {
    let mut end = bytes.len();
    while end > min_len && bytes[end - 1] == 0xff {
        end -= 1;
    }
    (end + 1).min(bytes.len()) & !1
}

// ---------------------------------------------------------------------------
// Pass 1: literal-pool and basic-block boundary discovery
// ---------------------------------------------------------------------------

/// Byte-indexed classification produced by Pass 1.
pub(super) struct ImageMap {
    /// `true` at bytes belonging to a 4-byte PC-relative literal-pool constant.
    pub(super) is_pool: Vec<bool>,
    /// `true` at the start of a basic block (where register state must reset).
    pub(super) is_block: Vec<bool>,
}

impl ImageMap {
    pub(super) fn new(len: usize) -> Self {
        Self {
            is_pool: vec![false; len],
            is_block: vec![false; len],
        }
    }

    fn mark_pool(&mut self, image: &Image<'_>, pool_addr: u32) {
        if let Some(off) = image.addr_to_offset(pool_addr, 4) {
            self.is_pool[off..off + 4].fill(true);
        }
    }

    fn mark_block(&mut self, image: &Image<'_>, target: Option<u32>) {
        if let Some(off) = target.and_then(|addr| image.code_addr_to_offset(addr)) {
            self.is_block[off] = true;
        }
    }
}

/// Pass 1: decode instructions to mark literal-pool words and basic-block entries.
pub(super) fn collect_pools_and_blocks(image: &Image<'_>) -> ImageMap {
    let mut map = ImageMap::new(image.bytes.len());
    if image.code_start < image.bytes.len() {
        map.is_block[image.code_start] = true;
    }

    // Every exception/interrupt vector enters a fresh basic block.
    for target in image.exception_targets() {
        map.mark_block(image, Some(target));
    }

    let mut off = image.code_start;
    while off + 2 <= image.code_end {
        if map.is_pool[off] {
            off += 2;
            continue;
        }
        let (insn, len) = image.decode_at(off);
        match insn {
            Insn::LdrLiteral { pool_addr, .. } => map.mark_pool(image, pool_addr),
            Insn::Branch { target } => {
                // Both the target and the fall-through instruction start with
                // fresh register state.
                map.mark_block(image, target);
                if off + len < image.code_end {
                    map.is_block[off + len] = true;
                }
            }
            Insn::BranchLink { target } => {
                // Mark the callee entry as a basic block; the instruction right
                // after `BL` keeps only those `r4..=r7` registers statically
                // proven preserved by `target` (unless another branch also joins
                // there, in which case that branch sets `is_block[off + len]`).
                map.mark_block(image, target);
            }
            Insn::BranchCond { target } => map.mark_block(image, target),
            _ => {}
        }
        off += len;
    }

    map
}

// ---------------------------------------------------------------------------
// Pass 2: forbidden constant scan (literal pools and non-code data)
// ---------------------------------------------------------------------------

/// Scan 4-byte-aligned literal-pool and non-code data words for forbidden
/// Option Byte addresses, unlock keys, and (in apps) restricted peripheral bases.
///
/// Non-pool instruction pairs are skipped so adjacent 16-bit opcodes cannot
/// accidentally spell a peripheral address (for example `movs r2, #8` `0x2208`
/// followed by `ands r2, r0` `0x4002`).
pub(super) fn scan_forbidden_constants(
    policy: Policy,
    image: &Image<'_>,
    is_pool: &[bool],
) -> Result<(), AuditError> {
    let mut off = 0usize;
    while let Some(word) = image.read_u32_le(off) {
        let in_code = off >= image.code_start && off < image.code_end;
        if in_code && !is_pool[off] {
            off += 4;
            continue;
        }
        let addr = image.offset_to_addr(off);
        if (OPT_BYTES_BASE..OPT_BYTES_WORD_END).contains(&word) {
            return Err(AuditError::ForbiddenOptionBytesConstant { addr, value: word });
        }
        if word == FLASH_OPTKEYR {
            return Err(AuditError::ForbiddenOptKeyRegConstant { addr, value: word });
        }
        if (IOMUX_BASE..IOMUX_END).contains(&word) {
            return Err(AuditError::ForbiddenAppPeripheralConstant {
                peripheral: AppPeripheral::Iomux,
                addr,
                value: word,
            });
        }
        if word == STM32F4_OPT_KEY1 || word == STM32F4_OPT_KEY2 {
            return Err(AuditError::ForbiddenOptUnlockKeyConstant { addr, value: word });
        }
        if let Some(peripheral) = forbidden_peripheral_for_policy(policy, word) {
            return Err(AuditError::ForbiddenAppPeripheralConstant {
                peripheral,
                addr,
                value: word,
            });
        }
        off += 4;
    }
    Ok(())
}

const fn forbidden_peripheral_for_policy(policy: Policy, word: u32) -> Option<AppPeripheral> {
    match policy {
        Policy::Standalone => None,
        Policy::App => {
            if word >= SYSCFG_BASE && word < SYSCFG_END {
                Some(AppPeripheral::Syscfg)
            } else {
                None
            }
        }
    }
}
