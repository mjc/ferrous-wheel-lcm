//! A header can start a transfer. Only a verified body can supply a jump address.
use hk32f030m::hal::{
    flash::{self, FlashPage},
    gpio::PortsLocked,
    system,
};
use lcm_protocol::update::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_CODE_OFFSET, ImageVersion, MANIFEST_MAGIC,
    MIN_APP_LEN,
};
use vesc_protocol::crc16_update;

const FIELDS_LEN: usize = 24;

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
        assert!(OFFSET.is_multiple_of(size_of::<u32>()));
        assert!(OFFSET + size_of::<u32>() <= N);
    }
    let (words, _) = bytes.as_chunks::<{ size_of::<u32>() }>();
    u32::from_le_bytes(words[OFFSET / size_of::<u32>()])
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

pub(super) struct ParsedManifest {
    version: ImageVersion,
    entry: u32,
}

pub(super) struct VerifiedEntry(u32);

impl VerifiedEntry {
    #[inline(always)]
    pub(super) fn boot(self, _ports: PortsLocked) -> ! {
        #[expect(
            unsafe_code,
            reason = "branch to a verified image from locked startup hardware"
        )]
        // SAFETY: verification bounds the Thumb entry to the image. GPIO can
        // only be locked through startup, which keeps IRQs masked and uses MSP.
        unsafe {
            system::jump_with_msp(hk32f030m::INITIAL_MSP, self.0)
        }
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

pub(super) enum InstallTarget {
    Application,
    BootloaderUpdater,
}

impl ParsedManifest {
    // Only the app has its Reset vector immediately after the magic.
    // The updater reserves its first 128 bytes for the boot header.
    pub(super) fn target(&self) -> InstallTarget {
        if self.entry == APP_ENTRY_PC {
            InstallTarget::Application
        } else {
            InstallTarget::BootloaderUpdater
        }
    }
}

pub(super) fn header(manifest: &FlashPage) -> Option<ParsedManifest> {
    verify_manifest(manifest, Check::Header)
}

#[inline(never)]
fn verify_manifest(manifest: &FlashPage, check: Check) -> Option<ParsedManifest> {
    let page = &manifest.bytes;
    let (fields, _) = page.split_first_chunk::<FIELDS_LEN>()?;
    let base = APP_BASE;
    let m0 = read_u32_le::<FIELDS_LEN, 0>(fields);
    let m1 = read_u32_le::<FIELDS_LEN, 4>(fields);
    if read_u32_le::<FIELDS_LEN, 8>(fields) != base || m0 != MAGIC_LO || m1 != MAGIC_HI {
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
        let (expected_w1, min_entry_off) =
            if w0 == u32::from_le_bytes(*lcm_protocol::update::BL_SLOT_B_MAGIC) {
                (entry_pc, 16u32)
            } else if w0 == m0 {
                (m1, APP_CODE_OFFSET_U32)
            } else {
                return None;
            };
        if read_u32_le::<APP_BODY_SIZE, 4>(body) != expected_w1 {
            return None;
        }
        if (entry_pc & 1) == 0 || entry_pc <= base + min_entry_off || entry_pc >= base + size {
            return None;
        }
        let calc = crc16_update(crc16_update(0, fields), body);
        let (_, crc_bytes) = page.split_last_chunk::<2>()?;
        if calc != u16::from_be_bytes(*crc_bytes) {
            return None;
        }
    }
    ImageVersion::try_new(read_u32_le::<FIELDS_LEN, 12>(fields)).map(|version| ParsedManifest {
        version,
        entry: entry_pc,
    })
}

#[inline(always)]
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
