//! Rev 3 Stage 0 wire frame codecs and single-slot transfer state machine.

use hk32f030m::PAGE_SIZE;
use vesc_protocol::{LeReader, LeWriter, parse_short_frame, seal_short_frame};

use super::layout::{
    APP_BODY_SIZE, CONFIRM_LEN, DATA_OFFSET, DONE_PAGE_INDEX, FIELDS_LEN, FRAME_PREFIX,
    MANIFEST_PAGE_INDEX, REQUEST_LEN, REQUEST_PAYLOAD_LEN, RESPONSE_LEN, Stage0BodyPage,
    Stage0PageIndex, Stage0Storage,
};
use super::manifest::{
    ParsedManifest, fill_manifest_page, parse_manifest, verify_app, verify_components,
};
use crate::recovery::ImageVersion;

#[inline(never)]
fn encode_control_frame(frame: &mut [u8; REQUEST_LEN], page: u8, version: u32) {
    let mut writer = LeWriter::new(&mut frame[2..2 + REQUEST_PAYLOAD_LEN]);
    let _ = writer.write_bytes(&FRAME_PREFIX);
    let _ = writer.write_u8(0);
    let _ = writer.write_u8(page);
    let _ = writer.write_u32(version);
    let _ = seal_short_frame(frame);
}

/// Result of accepting one Stage 0 transfer response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage0Step {
    /// Response did not match the outstanding request; retry the current page.
    Retry,
    /// Request the given page next.
    Request(Stage0PageIndex),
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
        page: Stage0BodyPage,
        manifest: PendingManifest,
    },
    Installed(ImageVersion),
    Failed,
}

/// Single-slot installer. A previous image is invalidated before body page zero.
pub struct Stage0Transfer {
    phase: Phase,
    current: Option<ImageVersion>,
}

impl Default for Stage0Transfer {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Stage0Transfer {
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
    #[must_use]
    pub fn confirmation_into(&self, frame: &mut [u8; CONFIRM_LEN]) -> bool {
        let Phase::Installed(version) = self.phase else {
            return false;
        };
        encode_control_frame(frame, DONE_PAGE_INDEX, version.get());
        true
    }

    /// Validate and install a response, using its first 128 bytes as flash scratch.
    #[inline(never)]
    pub fn accept_in_place(
        &mut self,
        flash: &mut impl Stage0Storage,
        frame: &mut [u8; RESPONSE_LEN],
    ) -> Stage0Step {
        match self.phase {
            Phase::Failed => return Stage0Step::Failed,
            Phase::Installed(version) => return Stage0Step::Installed(version),
            Phase::AwaitManifest | Phase::Receiving { .. } => {}
        }
        let Some(payload) = parse_short_frame(frame) else {
            return Stage0Step::Retry;
        };
        let mut reader = LeReader::new(payload);
        let (Ok(prefix), Ok(0), Ok(page), Ok(rawver)) = (
            reader.read_array::<5>(),
            reader.read_u8(),
            reader.read_u8(),
            reader.read_u32(),
        ) else {
            return Stage0Step::Retry;
        };
        if prefix != FRAME_PREFIX || reader.remaining() != PAGE_SIZE {
            return Stage0Step::Retry;
        }
        match self.phase {
            Phase::AwaitManifest => {
                if page != MANIFEST_PAGE_INDEX {
                    return Stage0Step::Retry;
                }
                let Some((_, tail)) = frame.split_first_chunk::<DATA_OFFSET>() else {
                    return Stage0Step::Retry;
                };
                let Some((data, _)) = tail.split_first_chunk::<PAGE_SIZE>() else {
                    return Stage0Step::Retry;
                };
                let Some(parsed) = parse_manifest(data) else {
                    return Stage0Step::Retry;
                };
                let pending = PendingManifest {
                    parsed,
                    current: rawver,
                };
                let Some((scratch, _)) = frame.split_first_chunk_mut::<PAGE_SIZE>() else {
                    return self.fail();
                };
                scratch.fill(0xff);
                if !flash.replace_page(Stage0PageIndex::MANIFEST, scratch) {
                    return self.fail();
                }
                self.phase = Phase::Receiving {
                    page: Stage0BodyPage::FIRST,
                    manifest: pending,
                };
                Stage0Step::Request(Stage0BodyPage::FIRST.as_page_index())
            }
            Phase::Receiving {
                page: expected,
                manifest,
            } => {
                if page != expected.as_u8() || rawver != manifest.current {
                    return Stage0Step::Retry;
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
                    Stage0Step::Request(next.as_page_index())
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
                    if !verify_components(body, fields, manifest.parsed.crc, manifest.parsed.size)
                        || !flash.replace_page(Stage0PageIndex::MANIFEST, scratch)
                        || verify_app(flash.app_slot()) != Some(manifest.parsed.version)
                    {
                        return self.fail();
                    }
                    self.phase = Phase::Installed(manifest.parsed.version);
                    Stage0Step::Installed(manifest.parsed.version)
                }
            }
            Phase::Installed(v) => Stage0Step::Installed(v),
            Phase::Failed => Stage0Step::Failed,
        }
    }

    fn fail(&mut self) -> Stage0Step {
        self.phase = Phase::Failed;
        Stage0Step::Failed
    }
}

/// A decoded Stage 0 request or completion confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage0WireEvent {
    /// Request one application page, with the currently installed version.
    Request {
        /// Requested application page.
        page: Stage0PageIndex,
        /// Version currently installed on the device, or zero if none.
        current_version: u32,
    },
    /// Confirm that the requested version was installed.
    Confirm {
        /// Version installed by the device.
        version: ImageVersion,
    },
}

/// Decode a Stage 0 request payload, excluding its two-byte short-frame header.
#[must_use]
pub fn decode_request_payload(payload: &[u8]) -> Option<Stage0WireEvent> {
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
        Some(Stage0WireEvent::Confirm {
            version: ImageVersion::try_new(version)?,
        })
    } else {
        Some(Stage0WireEvent::Request {
            page: Stage0PageIndex::try_new(page)?,
            current_version: version,
        })
    }
}

/// Encode one Stage 0 page response from its request payload and page bytes.
pub fn encode_response_into(
    request_payload: &[u8; REQUEST_PAYLOAD_LEN],
    page_bytes: &[u8; PAGE_SIZE],
    out: &mut [u8; RESPONSE_LEN],
) -> bool {
    let Some(Stage0WireEvent::Request {
        page,
        current_version,
    }) = decode_request_payload(request_payload)
    else {
        return false;
    };
    let mut writer = LeWriter::new(&mut out[2..2 + REQUEST_PAYLOAD_LEN + PAGE_SIZE]);
    if writer.write_bytes(&FRAME_PREFIX).is_err()
        || writer.write_u8(0).is_err()
        || writer.write_u8(page.as_u8()).is_err()
        || writer.write_u32(current_version).is_err()
        || writer.write_bytes(page_bytes).is_err()
    {
        return false;
    }
    seal_short_frame(out)
}
