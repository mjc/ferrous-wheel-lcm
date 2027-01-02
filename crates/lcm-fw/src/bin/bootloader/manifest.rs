//! A header can start a transfer. Only a verified body can supply a jump address.
use hk32f030m::hal::{
    flash::{FlashPage, MainFlash},
    gpio::PortsLocked,
    system,
};
use lcm_protocol::update::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_CODE_OFFSET_U32, APP_MARKER, BL_HEADER_LEN,
    BL_SLOT_B_MAGIC, ImageVersion, MANIFEST_FIELDS_LEN, manifest_version, validate_manifest_header,
};
use vesc_protocol::crc16_update;

const APP_ENTRY_PC: u32 = APP_BASE + APP_CODE_OFFSET_U32 + 1;
const BL_HEADER_LEN_U32: u32 = 16;
const _: () = assert!(BL_HEADER_LEN == 16);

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

#[derive(Debug)]
pub(super) struct Error;

pub(super) struct Header {
    pub(super) version: ImageVersion,
    entry: u32,
}

impl Header {
    // Only the app has its Reset vector immediately after the magic.
    // The updater reserves its first 128 bytes for the boot header.
    pub(super) fn requires_unlocked_flash(&self) -> bool {
        self.entry != APP_ENTRY_PC
    }
}

enum Verification {
    Header,
    Full,
}

enum BodyHeader {
    Application,
    Updater,
}

impl BodyHeader {
    fn parse(body: &[u8; APP_BODY_SIZE], entry_pc: u32) -> Result<Self, Error> {
        let (words, _) = body.as_chunks::<4>();
        let (marker, _) = APP_MARKER.as_chunks::<4>();
        let (kind, expected) = match words[0] {
            magic if magic == marker[0] => (Self::Application, marker[1]),
            magic if magic == *BL_SLOT_B_MAGIC && entry_pc > APP_BASE + BL_HEADER_LEN_U32 => {
                (Self::Updater, entry_pc.to_le_bytes())
            }
            _ => return Err(Error),
        };
        (words[1] == expected).then_some(kind).ok_or(Error)
    }
}

#[inline(never)]
fn inspect(flash: &MainFlash, page: &FlashPage, mode: Verification) -> Option<Header> {
    let (_, entry_pc) = validate_manifest_header(&page.bytes).ok()?;
    if matches!(mode, Verification::Full) {
        let body = flash.region::<APP_BASE, APP_BODY_SIZE>();
        // `PVAPP004` manifest CRC-16 below covers the entire body; `lcm-shim` verifies
        // `FWB2`'s header FNV-1a on Slot B fallback, so only check header/entry bounds here.
        BodyHeader::parse(body, entry_pc).ok()?;
        let fields = &page.bytes[..MANIFEST_FIELDS_LEN];
        let calc = crc16_update(crc16_update(0, fields), body);
        let (_, crc_bytes) = page.bytes.split_last_chunk::<2>()?;
        if calc != u16::from_be_bytes(*crc_bytes) {
            return None;
        }
    }
    manifest_version(&page.bytes).ok().map(|version| Header {
        version,
        entry: entry_pc,
    })
}

pub(super) fn header(flash: &MainFlash, page: &FlashPage) -> Option<Header> {
    inspect(flash, page, Verification::Header)
}

#[inline(always)]
pub(super) fn verify(flash: &MainFlash, page: &FlashPage) -> Result<BootableApp, Error> {
    let parsed = inspect(flash, page, Verification::Full).ok_or(Error)?;
    Ok(BootableApp {
        version: parsed.version,
        entry: VerifiedEntry(parsed.entry),
    })
}

pub(super) fn installed(flash: &MainFlash) -> Option<BootableApp> {
    verify(
        flash,
        flash.page_aligned::<{ APP_BASE + APP_BODY_SIZE_U32 }>(),
    )
    .ok()
}
