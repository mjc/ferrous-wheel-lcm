//! firmware update wire frame codecs and single-slot transfer state machine.

use hk32f030m::PAGE_SIZE;
use vesc_protocol::{LeWriter, parse_short_frame, seal_short_frame};

#[cfg(not(target_os = "none"))]
use super::layout::CONFIRM_LEN;
use super::layout::{
    APP_BODY_SIZE, BodyPage, DATA_OFFSET, DONE_PAGE_INDEX, FRAME_PREFIX, MANIFEST_FIELDS_LEN,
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
enum InstallerState {
    AwaitManifest {
        current: Option<ImageVersion>,
    },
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
    state: InstallerState,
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
            state: InstallerState::AwaitManifest { current: installed },
        }
    }

    /// Current expected page request.
    #[must_use]
    pub const fn requested_page(&self) -> u8 {
        match self.state {
            InstallerState::AwaitManifest { .. } => MANIFEST_PAGE_INDEX,
            InstallerState::Receiving { page, .. } => page.as_u8(),
            InstallerState::Installed(_) | InstallerState::Failed => DONE_PAGE_INDEX,
        }
    }

    /// Encode the next page request. The current installed version is included
    /// until the manifest is invalidated; subsequent requests use version zero.
    pub fn request_into(&self, frame: &mut [u8; REQUEST_LEN]) {
        let version = match self.state {
            InstallerState::AwaitManifest { current } => current.map_or(0, ImageVersion::get),
            InstallerState::Receiving { manifest, .. } => manifest.current,
            InstallerState::Installed(v) => v.get(),
            InstallerState::Failed => 0,
        };
        encode_control_frame(frame, self.requested_page(), version);
    }

    /// Encode the completion confirmation after a successful manifest commit.
    #[cfg(not(target_os = "none"))]
    #[must_use]
    pub fn confirmation_into(&self, frame: &mut [u8; CONFIRM_LEN]) -> bool {
        let InstallerState::Installed(version) = self.state else {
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
        match self.state {
            InstallerState::Failed => return InstallStep::Failed,
            InstallerState::Installed(version) => return InstallStep::Installed(version),
            InstallerState::AwaitManifest { .. } | InstallerState::Receiving { .. } => {}
        }
        let Some(payload) = parse_short_frame(frame) else {
            return InstallStep::Retry;
        };
        if payload.len() != RESPONSE_LEN - vesc_protocol::SHORT_FRAME_OVERHEAD {
            return InstallStep::Retry;
        }
        let Some((page, rawver)) = decode_header(payload) else {
            return InstallStep::Retry;
        };
        let (data_chunks, _) = frame[DATA_OFFSET..].as_chunks::<PAGE_SIZE>();
        let data = &data_chunks[0];
        match self.state {
            InstallerState::AwaitManifest { .. } => {
                if page != MANIFEST_PAGE_INDEX {
                    return InstallStep::Retry;
                }
                let Some(parsed) = parse_manifest(data) else {
                    return InstallStep::Retry;
                };
                let pending = PendingManifest {
                    parsed,
                    current: rawver,
                };
                let (scratch_chunks, _) = frame.as_chunks_mut::<PAGE_SIZE>();
                let scratch = &mut scratch_chunks[0];
                scratch.fill(0xff);
                if !flash.replace_page(PageIndex::MANIFEST, scratch) {
                    return self.fail();
                }
                self.state = InstallerState::Receiving {
                    page: BodyPage::FIRST,
                    manifest: pending,
                };
                InstallStep::Request(BodyPage::FIRST.as_page_index())
            }
            InstallerState::Receiving {
                page: expected,
                manifest,
            } => {
                if page != expected.as_u8() || rawver != manifest.current {
                    return InstallStep::Retry;
                }
                if !flash.replace_page(expected.as_page_index(), data) {
                    return self.fail();
                }
                if let Some(next) = expected.next() {
                    self.state = InstallerState::Receiving {
                        page: next,
                        manifest,
                    };
                    InstallStep::Request(next.as_page_index())
                } else {
                    let (scratch_chunks, _) = frame.as_chunks_mut::<PAGE_SIZE>();
                    let scratch = &mut scratch_chunks[0];
                    fill_manifest_page(scratch, manifest.parsed);
                    let (field_chunks, _) = scratch.as_chunks::<MANIFEST_FIELDS_LEN>();
                    let fields = &field_chunks[0];
                    let (body_chunks, _) = flash.app_slot().as_chunks::<APP_BODY_SIZE>();
                    let body = &body_chunks[0];
                    if !verify_components(body, fields, manifest.parsed)
                        || !flash.replace_page(PageIndex::MANIFEST, scratch)
                        || verify_app(flash.app_slot()) != Some(manifest.parsed.version)
                    {
                        return self.fail();
                    }
                    self.state = InstallerState::Installed(manifest.parsed.version);
                    InstallStep::Installed(manifest.parsed.version)
                }
            }
            InstallerState::Installed(v) => InstallStep::Installed(v),
            InstallerState::Failed => InstallStep::Failed,
        }
    }

    fn fail(&mut self) -> InstallStep {
        self.state = InstallerState::Failed;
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
    let (page, version) = decode_header(payload)?;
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

fn decode_header(payload: &[u8]) -> Option<(u8, u32)> {
    if payload.len() < REQUEST_PAYLOAD_LEN {
        return None;
    }
    if payload[..5] != FRAME_PREFIX || payload[5] != 0 {
        return None;
    }
    let page = payload[6];
    let version = u32::from_le_bytes([payload[7], payload[8], payload[9], payload[10]]);
    Some((page, version))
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
    encode_page_response_into(page, current_version, page_bytes, out);
    true
}

/// Encode one bootloader page response from already-decoded request fields.
pub fn encode_page_response_into(
    page: PageIndex,
    current_version: u32,
    page_bytes: &[u8; PAGE_SIZE],
    out: &mut [u8; RESPONSE_LEN],
) {
    write_control_fields(out, page.as_u8(), current_version);
    let data = &mut out[DATA_OFFSET..DATA_OFFSET + PAGE_SIZE];
    for (dst, src) in data.iter_mut().zip(page_bytes) {
        *dst = *src;
    }
    let _ = seal_short_frame(out);
}
