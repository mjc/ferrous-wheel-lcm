//! firmware update wire frame codecs and single-slot transfer state machine.

use hk32f030m::PAGE_SIZE;
use vesc_protocol::{LeReader, LeWriter, parse_short_frame, seal_short_frame};

#[cfg(not(target_os = "none"))]
use super::layout::CONFIRM_LEN;
use super::layout::{
    APP_BODY_SIZE, BodyPage, DATA_OFFSET, DONE_PAGE_INDEX, FIELDS_LEN, FRAME_PREFIX,
    MANIFEST_PAGE_INDEX, PageIndex, REQUEST_LEN, REQUEST_PAYLOAD_LEN, RESPONSE_LEN, Storage,
};
use super::manifest::{
    ParsedManifest, fill_manifest_page, parse_manifest, verify_app, verify_components,
};
use crate::ImageVersion;

fn encode_control_frame(frame: &mut [u8; REQUEST_LEN], page: u8, version: u32) {
    write_control_fields(frame, page, version);
    let _ = seal_short_frame(frame);
}

// Requests, confirmations and page replies share a wire header.
fn write_control_fields<const N: usize>(frame: &mut [u8; N], page: u8, version: u32) {
    const {
        assert!(N >= DATA_OFFSET);
        assert!(DATA_OFFSET == 2 + REQUEST_PAYLOAD_LEN);
        assert!(REQUEST_PAYLOAD_LEN == FRAME_PREFIX.len() + 2 + size_of::<u32>());
    }
    let mut writer = LeWriter::new(&mut frame[2..DATA_OFFSET]);
    let _ = writer.write_bytes(&FRAME_PREFIX);
    let _ = writer.write_u8(0);
    let _ = writer.write_u8(page);
    let _ = writer.write_u32(version);
}

/// Result of accepting one bootloader transfer response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStep {
    /// Response did not match the outstanding request; retry the current page.
    Retry,
    /// Request the given page next.
    Request(PageIndex),
    /// The new image is committed and verified.
    Installed(ImageVersion),
    /// A malformed response or failed flash operation ended the transfer.
    Failed,
}

#[derive(Clone, Copy)]
struct PendingManifest {
    parsed: ParsedManifest,
    current: u32,
}

#[derive(Clone, Copy)]
enum Phase {
    AwaitManifest,
    Receiving {
        page: BodyPage,
        manifest: PendingManifest,
    },
    Installed(ImageVersion),
    Failed,
}

/// Host reference model for the single-slot bootloader transfer state machine.
///
/// A previous image is invalidated before body page zero. Bare-metal
/// `lcm-bootloader` implements the compact target-side protocol directly.
pub struct Installer {
    phase: Phase,
    current: Option<ImageVersion>,
}

impl Default for Installer {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Installer {
    /// Start an installer requesting the manifest page.
    #[must_use]
    pub const fn new(installed: Option<ImageVersion>) -> Self {
        Self {
            phase: Phase::AwaitManifest,
            current: installed,
        }
    }

    /// Current expected page request.
    #[must_use]
    pub const fn requested_page(&self) -> u8 {
        match self.phase {
            Phase::AwaitManifest => MANIFEST_PAGE_INDEX,
            Phase::Receiving { page, .. } => page.as_u8(),
            Phase::Installed(_) | Phase::Failed => DONE_PAGE_INDEX,
        }
    }

    /// Encode the next page request. The current installed version is included
    /// until the manifest is invalidated; subsequent requests use version zero.
    pub fn request_into(&self, frame: &mut [u8; REQUEST_LEN]) {
        let version = match self.phase {
            Phase::AwaitManifest => self.current.map_or(0, ImageVersion::get),
            Phase::Receiving { manifest, .. } => manifest.current,
            Phase::Installed(v) => v.get(),
            Phase::Failed => 0,
        };
        encode_control_frame(frame, self.requested_page(), version);
    }

    /// Encode the completion confirmation after a successful manifest commit.
    #[cfg(not(target_os = "none"))]
    #[must_use]
    pub fn confirmation_into(&self, frame: &mut [u8; CONFIRM_LEN]) -> bool {
        let Phase::Installed(version) = self.phase else {
            return false;
        };
        encode_control_frame(frame, DONE_PAGE_INDEX, version.get());
        true
    }

    /// Validate and install a response, using its first 128 bytes as flash scratch.
    pub fn accept_in_place(
        &mut self,
        flash: &mut impl Storage,
        frame: &mut [u8; RESPONSE_LEN],
    ) -> InstallStep {
        match self.phase {
            Phase::Failed => return InstallStep::Failed,
            Phase::Installed(version) => return InstallStep::Installed(version),
            Phase::AwaitManifest | Phase::Receiving { .. } => {}
        }
        let Some(payload) = parse_short_frame(frame) else {
            return InstallStep::Retry;
        };
        let mut reader = LeReader::new(payload);
        let (Ok(prefix), Ok(0), Ok(page), Ok(rawver)) = (
            reader.read_array::<5>(),
            reader.read_u8(),
            reader.read_u8(),
            reader.read_u32(),
        ) else {
            return InstallStep::Retry;
        };
        if prefix != FRAME_PREFIX || reader.remaining() != PAGE_SIZE {
            return InstallStep::Retry;
        }
        match self.phase {
            Phase::AwaitManifest => {
                if page != MANIFEST_PAGE_INDEX {
                    return InstallStep::Retry;
                }
                let Some((_, tail)) = frame.split_first_chunk::<DATA_OFFSET>() else {
                    return InstallStep::Retry;
                };
                let Some((data, _)) = tail.split_first_chunk::<PAGE_SIZE>() else {
                    return InstallStep::Retry;
                };
                let Some(parsed) = parse_manifest(data) else {
                    return InstallStep::Retry;
                };
                let pending = PendingManifest {
                    parsed,
                    current: rawver,
                };
                let Some((scratch, _)) = frame.split_first_chunk_mut::<PAGE_SIZE>() else {
                    return self.fail();
                };
                scratch.fill(0xff);
                if !flash.replace_page(PageIndex::MANIFEST, scratch) {
                    return self.fail();
                }
                self.phase = Phase::Receiving {
                    page: BodyPage::FIRST,
                    manifest: pending,
                };
                InstallStep::Request(BodyPage::FIRST.as_page_index())
            }
            Phase::Receiving {
                page: expected,
                manifest,
            } => {
                if page != expected.as_u8() || rawver != manifest.current {
                    return InstallStep::Retry;
                }
                let Some((_, tail)) = frame.split_first_chunk::<DATA_OFFSET>() else {
                    return self.fail();
                };
                let Some((data, _)) = tail.split_first_chunk::<PAGE_SIZE>() else {
                    return self.fail();
                };
                if !flash.replace_page(expected.as_page_index(), data) {
                    return self.fail();
                }
                if let Some(next) = expected.next() {
                    self.phase = Phase::Receiving {
                        page: next,
                        manifest,
                    };
                    InstallStep::Request(next.as_page_index())
                } else {
                    let Some((scratch, _)) = frame.split_first_chunk_mut::<PAGE_SIZE>() else {
                        return self.fail();
                    };
                    fill_manifest_page(scratch, manifest.parsed);
                    let Some((fields, _)) = scratch.split_first_chunk::<FIELDS_LEN>() else {
                        return self.fail();
                    };
                    let Some((body, _)) = flash.app_slot().split_first_chunk::<APP_BODY_SIZE>()
                    else {
                        return self.fail();
                    };
                    if !verify_components(
                        body,
                        fields,
                        manifest.parsed.crc,
                        manifest.parsed.size,
                        manifest.parsed.entry_pc,
                    ) || !flash.replace_page(PageIndex::MANIFEST, scratch)
                        || verify_app(flash.app_slot()) != Some(manifest.parsed.version)
                    {
                        return self.fail();
                    }
                    self.phase = Phase::Installed(manifest.parsed.version);
                    InstallStep::Installed(manifest.parsed.version)
                }
            }
            Phase::Installed(v) => InstallStep::Installed(v),
            Phase::Failed => InstallStep::Failed,
        }
    }

    fn fail(&mut self) -> InstallStep {
        self.phase = Phase::Failed;
        InstallStep::Failed
    }
}

/// A decoded bootloader request or completion confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    /// Request one application page, with the currently installed version.
    Request {
        /// Requested application page.
        page: PageIndex,
        /// Version currently installed on the device, or zero if none.
        current_version: u32,
    },
    /// Confirm that the requested version was installed.
    Confirm {
        /// Version installed by the device.
        version: ImageVersion,
    },
}

/// Decode a bootloader request payload, excluding its two-byte short-frame header.
#[must_use]
pub fn decode_request_payload(payload: &[u8]) -> Option<Message> {
    if payload.len() != REQUEST_PAYLOAD_LEN {
        return None;
    }
    let mut reader = LeReader::new(payload);
    if reader.read_array::<5>().ok()? != FRAME_PREFIX || reader.read_u8().ok()? != 0 {
        return None;
    }
    let page = reader.read_u8().ok()?;
    let version = reader.read_u32().ok()?;
    if page == DONE_PAGE_INDEX {
        Some(Message::Confirm {
            version: ImageVersion::try_new(version)?,
        })
    } else {
        Some(Message::Request {
            page: PageIndex::try_new(page)?,
            current_version: version,
        })
    }
}

/// Encode one bootloader page response from its request payload and page bytes.
pub fn encode_response_into(
    request_payload: &[u8; REQUEST_PAYLOAD_LEN],
    page_bytes: &[u8; PAGE_SIZE],
    out: &mut [u8; RESPONSE_LEN],
) -> bool {
    let Some(Message::Request {
        page,
        current_version,
    }) = decode_request_payload(request_payload)
    else {
        return false;
    };
    encode_page_response_into(page, current_version, page_bytes, out)
}

/// Encode one bootloader page response from already-decoded request fields.
pub fn encode_page_response_into(
    page: PageIndex,
    current_version: u32,
    page_bytes: &[u8; PAGE_SIZE],
    out: &mut [u8; RESPONSE_LEN],
) -> bool {
    write_control_fields(out, page.as_u8(), current_version);
    out[DATA_OFFSET..DATA_OFFSET + PAGE_SIZE].copy_from_slice(page_bytes);
    seal_short_frame(out)
}
