//! A header can start a transfer. Only a verified body can supply a jump address.
use super::crc::crc16;
use hk32f030m::{
    PAGE_SIZE,
    hal::flash::{self, FlashPage},
};
use lcm_protocol::update::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_CODE_OFFSET, ImageVersion, MANIFEST_MAGIC,
    MIN_APP_LEN,
};

const FIELDS_LEN: usize = 24;
const CRC_OFFSET: usize = PAGE_SIZE - 2;
const APP_CODE_OFFSET_U32: u32 = 8;
const APP_ENTRY_PC: u32 = APP_BASE + APP_CODE_OFFSET_U32 + 1;
const MIN_APP_LEN_U32: u32 = APP_CODE_OFFSET_U32 + 2;
const _: () = {
    assert!(APP_CODE_OFFSET == 8);
    assert!(MIN_APP_LEN == 10);
};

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
    Some(if parsed.entry == APP_ENTRY_PC {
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
        let min_entry_off = if w0 == u32::from_le_bytes(*lcm_protocol::update::BL_SLOT_B_MAGIC) {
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
        #[expect(unsafe_code, reason = "fixed nonempty header and body")]
        // SAFETY: both slices have fixed, nonzero lengths.
        let calc = unsafe { crc16(crc16(0, fields), body) };
        let (_, tail) = page.split_first_chunk::<CRC_OFFSET>()?;
        let (crc_bytes, _) = tail.split_first_chunk::<2>()?;
        if calc != u32::from(u16::from_be_bytes(*crc_bytes)) {
            return None;
        }
    }
    ImageVersion::try_new(read_u32_le::<FIELDS_LEN, 12>(fields)).map(|version| ParsedManifest {
        version,
        entry: entry_pc,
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
