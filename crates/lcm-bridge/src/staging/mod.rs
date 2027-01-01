//! RAM staging and firmware update UART page serving.
//!
//! The image is deliberately initialized in its final heap allocation: this
//! avoids placing a 14 KiB array temporary on the `LispBM` init stack.

use crate::protocol::OtaState;
use lcm_protocol::PAGE_SIZE;
use lcm_protocol::update;

/// Monotonic generation token used to reject stale asynchronous UART completions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionGen(u32);

impl SessionGen {
    const ZERO: Self = Self(0);

    const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

/// Bitmap for received application pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageBitmap {
    bits: [u32; 4],
    count: u8,
}

impl PageBitmap {
    /// Empty page bitmap.
    pub const EMPTY: Self = Self {
        bits: [0; 4],
        count: 0,
    };

    /// Mark a validated application page as received.
    pub fn mark(&mut self, page: update::PageIndex) {
        let index = usize::from(page.as_u8());
        let mask = 1_u32 << (index & 31);
        if let Some(slot) = self.bits.get_mut(index >> 5)
            && *slot & mask == 0
        {
            *slot |= mask;
            self.count = self.count.wrapping_add(1);
        }
    }

    /// Return whether a validated application page has been received.
    #[must_use]
    pub fn contains(&self, page: update::PageIndex) -> bool {
        let index = usize::from(page.as_u8());
        let mask = 1_u32 << (index & 31);
        self.bits
            .get(index >> 5)
            .is_some_and(|slot| *slot & mask != 0)
    }

    /// Return the count of unique pages marked in this bitmap (`0..=112`).
    #[must_use]
    pub const fn count(&self) -> u8 {
        self.count
    }

    /// Return true only when every image page is present.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.count == update::APP_PAGES_U8
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Staged,
    Fallback(&'static [u8; update::APP_SLOT_SIZE]),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading {
        received: PageBitmap,
    },
    Armed {
        source: Source,
        version: update::ImageVersion,
        served: PageBitmap,
        enter_ota_queued: bool,
        last_req_page: Option<update::PageIndex>,
        last_req_version: u32,
    },
    Done {
        source: Source,
        confirmed: u32,
        last_req_page: Option<update::PageIndex>,
        last_req_version: u32,
    },
}

/// Failure returned when verifying a staged image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmError {
    /// No upload is in progress.
    NotLoading,
    /// At least one of the 112 pages is missing.
    IncompletePages,
    /// CRC-16/XMODEM did not match.
    CrcMismatch,
    /// Rev 3 app manifest, marker, or vector table failed verification.
    InvalidImage,
}

/// Failure returned when storing a page in the staging image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritePageError {
    /// No upload is in progress.
    NotLoading,
}

/// Result of accepting a bootloader request or confirmation frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameStatus {
    /// A response frame was written to the provided output buffer.
    Response {
        /// UART write generation associated with the response.
        generation: SessionGen,
        /// Application page encoded in the response.
        page: update::PageIndex,
    },
    /// A valid completion frame matched the armed session.
    Confirmed {
        /// New generation after completion invalidated the armed session.
        generation: SessionGen,
    },
    /// Frame was malformed, unrelated, or the transfer was not armed.
    Ignored,
}

/// Single-image staging state and firmware update page source.
pub struct StagedImage {
    phase: Phase,
    generation: SessionGen,
    image: [u8; update::APP_SLOT_SIZE],
}

#[cfg(test)]
impl Default for StagedImage {
    fn default() -> Self {
        Self::new()
    }
}

impl StagedImage {
    /// Construct a zero-filled idle staging state (host tests and small contexts).
    #[cfg(test)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: Phase::Idle,
            generation: SessionGen::ZERO,
            image: [0; update::APP_SLOT_SIZE],
        }
    }

    /// Initialize the large image buffer in its final heap location.
    #[must_use]
    pub fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible> {
        vescpkg_rs::init_in_place!(Self {
            phase: Phase::Idle,
            generation: SessionGen::ZERO,
            image: vescpkg_rs::init_zeroed_bytes(),
        })
    }

    /// Begin a fresh upload and invalidate completions from any prior session.
    pub fn begin(&mut self) -> SessionGen {
        self.generation = self.generation.next();
        self.phase = Phase::Loading {
            received: PageBitmap::EMPTY,
        };
        self.generation
    }

    /// Return the current UART session generation.
    #[must_use]
    pub const fn generation(&self) -> SessionGen {
        self.generation
    }

    /// Return the current session token only while an image can be served.
    #[must_use]
    pub const fn armed_generation(&self) -> Option<SessionGen> {
        match &self.phase {
            Phase::Armed { .. } => Some(self.generation),
            Phase::Idle | Phase::Loading { .. } | Phase::Done { .. } => None,
        }
    }

    /// Return the number of unique pages served in the current armed session.
    #[must_use]
    pub const fn served_count(&self) -> u8 {
        match &self.phase {
            Phase::Armed { served, .. } => served.count(),
            Phase::Done { .. } => update::APP_PAGES_U8,
            Phase::Idle | Phase::Loading { .. } => 0,
        }
    }

    /// Store one complete page in an active upload.
    ///
    /// # Errors
    ///
    /// Returns [`WritePageError::NotLoading`] if no upload is active.
    pub fn write_page(
        &mut self,
        page: update::PageIndex,
        bytes: &[u8; PAGE_SIZE],
    ) -> Result<(), WritePageError> {
        let Phase::Loading { received } = &mut self.phase else {
            return Err(WritePageError::NotLoading);
        };
        let Some(dst) = self
            .image
            .as_chunks_mut::<PAGE_SIZE>()
            .0
            .get_mut(usize::from(page.as_u8()))
        else {
            return Err(WritePageError::NotLoading);
        };
        *dst = *bytes;
        received.mark(page);
        Ok(())
    }

    /// Verify complete image CRC-16/XMODEM, manifest, and vectors, then arm the staged RAM image.
    ///
    /// # Errors
    ///
    /// Returns [`ArmError::NotLoading`] if no upload is active,
    /// [`ArmError::IncompletePages`] if any page is missing,
    /// [`ArmError::CrcMismatch`] when the image checksum differs, or
    /// [`ArmError::InvalidImage`] when the Rev 3 manifest or vectors fail verification.
    pub fn arm(&mut self, expected_crc16: u16) -> Result<(), ArmError> {
        let Phase::Loading { received } = &self.phase else {
            return Err(ArmError::NotLoading);
        };
        if !received.is_complete() {
            return Err(ArmError::IncompletePages);
        }
        if lcm_protocol::crc(&self.image) != expected_crc16 {
            return Err(ArmError::CrcMismatch);
        }
        let Some(version) = update::verify_app(&self.image) else {
            return Err(ArmError::InvalidImage);
        };
        self.phase = Phase::Armed {
            source: Source::Staged,
            version,
            served: PageBitmap::EMPTY,
            enter_ota_queued: false,
            last_req_page: None,
            last_req_version: 0,
        };
        Ok(())
    }

    /// Arm a compile-time embedded image from package `.rodata` flash.
    ///
    /// # Errors
    ///
    /// Returns [`ArmError::CrcMismatch`] when the image checksum differs, or
    /// [`ArmError::InvalidImage`] when the Rev 3 manifest or vectors fail verification.
    pub fn arm_fallback(
        &mut self,
        image: &'static [u8; update::APP_SLOT_SIZE],
        expected_crc16: u16,
    ) -> Result<(), ArmError> {
        if lcm_protocol::crc(image) != expected_crc16 {
            return Err(ArmError::CrcMismatch);
        }
        let Some(version) = update::verify_app(image) else {
            return Err(ArmError::InvalidImage);
        };
        self.generation = self.generation.next();
        self.phase = Phase::Armed {
            source: Source::Fallback(image),
            version,
            served: PageBitmap::EMPTY,
            enter_ota_queued: false,
            last_req_page: None,
            last_req_version: 0,
        };
        Ok(())
    }

    /// Cancel upload or serving and make earlier UART completions stale.
    pub fn reset(&mut self) {
        self.generation = self.generation.next();
        self.phase = Phase::Idle;
    }

    /// Encode a page response or record completion from an already-decoded event.
    pub(crate) fn handle_event(
        &mut self,
        event: update::Message,
        response: &mut [u8; update::RESPONSE_LEN],
    ) -> FrameStatus {
        if let update::Message::Request {
            page,
            current_version,
        } = &event
        {
            let Phase::Armed {
                last_req_page,
                last_req_version,
                ..
            } = &mut self.phase
            else {
                return FrameStatus::Ignored;
            };
            *last_req_page = Some(*page);
            *last_req_version = *current_version;
        }
        let Phase::Armed {
            source,
            version: expected_version,
            served,
            last_req_page,
            last_req_version,
            ..
        } = &self.phase
        else {
            return FrameStatus::Ignored;
        };
        match event {
            update::Message::Confirm { version } => {
                if version != *expected_version || !served.is_complete() {
                    return FrameStatus::Ignored;
                }
                self.phase = Phase::Done {
                    source: *source,
                    confirmed: version.get(),
                    last_req_page: *last_req_page,
                    last_req_version: *last_req_version,
                };
                self.generation = self.generation.next();
                FrameStatus::Confirmed {
                    generation: self.generation,
                }
            }
            update::Message::Request {
                page,
                current_version,
            } => {
                let page_index = usize::from(page.as_u8());
                let source_image = match *source {
                    Source::Staged => &self.image,
                    Source::Fallback(image) => image,
                };
                let Some(source_page) = source_image.as_chunks::<PAGE_SIZE>().0.get(page_index)
                else {
                    return FrameStatus::Ignored;
                };
                update::encode_page_response_into(page, current_version, source_page, response);
                FrameStatus::Response {
                    generation: self.generation,
                    page,
                }
            }
        }
    }

    /// Decode and validate a bootloader payload, then handle the resulting event.
    pub fn handle_payload(
        &mut self,
        payload: &[u8],
        response: &mut [u8; update::RESPONSE_LEN],
    ) -> FrameStatus {
        match update::decode_request_payload(payload) {
            Some(event) => self.handle_event(event, response),
            None => FrameStatus::Ignored,
        }
    }

    /// Record a completed UART page write only if its session generation is still current.
    pub fn record_response_sent(
        &mut self,
        generation: SessionGen,
        page: update::PageIndex,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        let Phase::Armed { served, .. } = &mut self.phase else {
            return false;
        };
        served.mark(page);
        true
    }

    pub(crate) fn queue_enter_ota(&mut self) -> bool {
        let Phase::Armed {
            enter_ota_queued, ..
        } = &mut self.phase
        else {
            return false;
        };
        *enter_ota_queued = true;
        true
    }

    pub(crate) fn take_enter_ota(&mut self) -> bool {
        let Phase::Armed {
            enter_ota_queued, ..
        } = &mut self.phase
        else {
            return false;
        };
        core::mem::replace(enter_ota_queued, false)
    }

    pub(crate) fn cancel_enter_ota(&mut self) {
        if let Phase::Armed {
            enter_ota_queued, ..
        } = &mut self.phase
        {
            *enter_ota_queued = false;
        }
    }

    pub(crate) const fn status(&self) -> (OtaState, u8, u8, u32, u32) {
        match &self.phase {
            Phase::Idle => (OtaState::Idle, 0, u8::MAX, 0, 0),
            Phase::Loading { .. } => (OtaState::Loading, 0, u8::MAX, 0, 0),
            Phase::Armed {
                served,
                last_req_page,
                last_req_version,
                ..
            } => {
                let (state, req_page, req_version) = match last_req_page {
                    Some(page) => (OtaState::Sending, page.as_u8(), *last_req_version),
                    None => (OtaState::Armed, u8::MAX, 0),
                };
                (state, served.count(), req_page, req_version, 0)
            }
            Phase::Done {
                source: _,
                last_req_page,
                last_req_version,
                confirmed,
            } => {
                let (req_page, req_version) = match last_req_page {
                    Some(page) => (page.as_u8(), *last_req_version),
                    None => (u8::MAX, 0),
                };
                (
                    OtaState::Done,
                    update::APP_PAGES_U8,
                    req_page,
                    req_version,
                    *confirmed,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests;
