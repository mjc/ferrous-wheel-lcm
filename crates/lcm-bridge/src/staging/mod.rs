//! RAM staging and Stage 0 Rev 3 UART page serving.
//!
//! The image is deliberately initialized in its final heap allocation: this
//! avoids placing a 14 KiB array temporary on the `LispBM` init stack.

use lcm_protocol::recovery::PAGE_SIZE;
use lcm_protocol::stage0::{self, crc32_ieee};

/// Monotonic generation token used to reject stale asynchronous UART completions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionGen(u32);

impl SessionGen {
    const ZERO: Self = Self(0);

    const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

/// Bitmap for all 112 independently received pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageMask112([u64; 2]);

impl PageMask112 {
    /// Empty page bitmap.
    pub const EMPTY: Self = Self([0; 2]);

    /// Mark a validated application page as received.
    pub fn mark(&mut self, page: stage0::Stage0PageIndex) {
        let [lower, upper] = &mut self.0;
        let index = page.as_u8();
        if index < 64 {
            *lower |= 1_u64 << index;
        } else {
            *upper |= 1_u64 << index.saturating_sub(64);
        }
    }

    /// Return whether a validated application page has been received.
    #[must_use]
    pub fn contains(self, page: stage0::Stage0PageIndex) -> bool {
        let [lower, upper] = self.0;
        let index = page.as_u8();
        if index < 64 {
            lower & (1_u64 << index) != 0
        } else {
            upper & (1_u64 << index.saturating_sub(64)) != 0
        }
    }

    /// Return the count of unique pages marked in this bitmap (`0..=108`).
    #[must_use]
    pub const fn count(self) -> u8 {
        let [lower, upper] = self.0;
        let total = lower.count_ones().saturating_add(upper.count_ones());
        let [lsb, _, _, _] = total.to_le_bytes();
        lsb
    }

    /// Return true only when every image page is present.
    #[must_use]
    pub const fn is_complete(self) -> bool {
        const UPPER_BITS: u32 = u32::from_le_bytes([stage0::APP_PAGES_U8 - 64, 0, 0, 0]);
        const UPPER_COMPLETE: u64 = (1_u64 << UPPER_BITS) - 1;
        let [lower, upper] = self.0;
        lower == u64::MAX && upper == UPPER_COMPLETE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Staged,
    Fallback(&'static [u8; stage0::APP_SLOT_SIZE]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading(PageMask112),
    Armed {
        source: Source,
        version: stage0::ImageVersion,
        served: PageMask112,
    },
    Done(Source),
}

/// Failure returned when verifying a staged image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmError {
    /// No upload is in progress.
    NotLoading,
    /// At least one of the 108 pages is missing.
    IncompletePages,
    /// IEEE CRC-32 or CRC-16/XMODEM did not match.
    CrcMismatch,
    /// Rev 3 Stage 1 manifest, marker, or vector table failed verification.
    InvalidImage,
}

/// Failure returned when storing a page in the staging image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritePageError {
    /// No upload is in progress.
    NotLoading,
}

/// Result of accepting a Stage 0 request or confirmation frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameStatus {
    /// A response frame was written to the provided output buffer.
    Response {
        /// UART write generation associated with the response.
        generation: SessionGen,
        /// Application page encoded in the response.
        page: stage0::Stage0PageIndex,
    },
    /// A valid completion frame matched the armed session.
    Confirmed {
        /// New generation after completion invalidated the armed session.
        generation: SessionGen,
    },
    /// Frame was malformed, unrelated, or the transfer was not armed.
    Ignored,
}

/// Single-image staging state and Stage 0 Rev 3 page source.
pub struct Stage0Staging {
    phase: Phase,
    generation: SessionGen,
    image: [u8; stage0::APP_SLOT_SIZE],
}

#[cfg(test)]
impl Default for Stage0Staging {
    fn default() -> Self {
        Self::new()
    }
}

impl Stage0Staging {
    /// Construct a zero-filled idle staging state (host tests and small contexts).
    #[cfg(test)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: Phase::Idle,
            generation: SessionGen::ZERO,
            image: [0; stage0::APP_SLOT_SIZE],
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
        self.phase = Phase::Loading(PageMask112::EMPTY);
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
        match self.phase {
            Phase::Armed { .. } => Some(self.generation),
            Phase::Idle | Phase::Loading(_) | Phase::Done(_) => None,
        }
    }

    /// Return the number of unique pages served in the current armed session.
    #[must_use]
    pub const fn served_count(&self) -> u8 {
        match self.phase {
            Phase::Armed { served, .. } => served.count(),
            Phase::Done(_) => stage0::APP_PAGES_U8,
            Phase::Idle | Phase::Loading(_) => 0,
        }
    }

    /// Store one complete page in an active upload.
    ///
    /// # Errors
    ///
    /// Returns [`WritePageError::NotLoading`] if no upload is active.
    pub fn write_page(
        &mut self,
        page: stage0::Stage0PageIndex,
        bytes: &[u8; PAGE_SIZE],
    ) -> Result<(), WritePageError> {
        let Phase::Loading(mut received) = self.phase else {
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
        dst.copy_from_slice(bytes);
        received.mark(page);
        self.phase = Phase::Loading(received);
        Ok(())
    }

    /// Verify complete image CRCs, manifest, and vectors, then arm the staged RAM image.
    ///
    /// # Errors
    ///
    /// Returns [`ArmError::NotLoading`] if no upload is active,
    /// [`ArmError::IncompletePages`] if any page is missing,
    /// [`ArmError::CrcMismatch`] when either image checksum differs, or
    /// [`ArmError::InvalidImage`] when the Rev 3 manifest or vectors fail verification.
    pub fn arm(&mut self, expected_crc32: u32, expected_crc16: u16) -> Result<(), ArmError> {
        let Phase::Loading(received) = self.phase else {
            return Err(ArmError::NotLoading);
        };
        if !received.is_complete() {
            return Err(ArmError::IncompletePages);
        }
        if crc32_ieee(&self.image) != expected_crc32
            || lcm_protocol::crc(&self.image) != expected_crc16
        {
            return Err(ArmError::CrcMismatch);
        }
        let Some(version) = stage0::verify_app(&self.image) else {
            return Err(ArmError::InvalidImage);
        };
        self.phase = Phase::Armed {
            source: Source::Staged,
            version,
            served: PageMask112::EMPTY,
        };
        Ok(())
    }

    /// Arm a compile-time embedded image from package `.rodata` flash.
    ///
    /// # Errors
    ///
    /// Returns [`ArmError::CrcMismatch`] when either image checksum differs, or
    /// [`ArmError::InvalidImage`] when the Rev 3 manifest or vectors fail verification.
    pub fn arm_fallback(
        &mut self,
        image: &'static [u8; stage0::APP_SLOT_SIZE],
        expected_crc32: u32,
        expected_crc16: u16,
    ) -> Result<(), ArmError> {
        if crc32_ieee(image) != expected_crc32 || lcm_protocol::crc(image) != expected_crc16 {
            return Err(ArmError::CrcMismatch);
        }
        let Some(version) = stage0::verify_app(image) else {
            return Err(ArmError::InvalidImage);
        };
        self.generation = self.generation.next();
        self.phase = Phase::Armed {
            source: Source::Fallback(image),
            version,
            served: PageMask112::EMPTY,
        };
        Ok(())
    }

    /// Cancel upload or serving and make earlier UART completions stale.
    pub fn reset(&mut self) {
        self.generation = self.generation.next();
        self.phase = Phase::Idle;
    }

    /// Accept a Stage 0 request/confirm wire frame and encode a page response.
    ///
    /// Rev 3 uses the 16-byte VESC short-frame request header. Page responses
    /// echo that header and append exactly one 128-byte image page.
    pub fn handle_frame(
        &mut self,
        frame: &[u8],
        response: &mut [u8; stage0::RESPONSE_LEN],
    ) -> FrameStatus {
        let Some(payload) = vesc_protocol::parse_short_frame(frame) else {
            return FrameStatus::Ignored;
        };
        let Some(event) = stage0::decode_request_payload(payload) else {
            return FrameStatus::Ignored;
        };
        let Phase::Armed {
            source,
            version: expected_version,
            served,
        } = self.phase
        else {
            return FrameStatus::Ignored;
        };
        let page = match event {
            stage0::Stage0WireEvent::Confirm { version } => {
                if version != expected_version || !served.is_complete() {
                    return FrameStatus::Ignored;
                }
                self.phase = Phase::Done(source);
                self.generation = self.generation.next();
                return FrameStatus::Confirmed {
                    generation: self.generation,
                };
            }
            stage0::Stage0WireEvent::Request { page, .. } => page,
        };
        let page_index = usize::from(page.as_u8());
        let source_image = match source {
            Source::Staged => &self.image,
            Source::Fallback(image) => image,
        };
        let Some(source_page) = source_image.as_chunks::<PAGE_SIZE>().0.get(page_index) else {
            return FrameStatus::Ignored;
        };
        let Ok(request_payload) = <&[u8; stage0::REQUEST_PAYLOAD_LEN]>::try_from(payload) else {
            return FrameStatus::Ignored;
        };
        if !stage0::encode_response_into(request_payload, source_page, response) {
            return FrameStatus::Ignored;
        }
        FrameStatus::Response {
            generation: self.generation,
            page,
        }
    }

    /// Record a completed UART page write only if its session generation is still current.
    pub fn record_response_sent(
        &mut self,
        generation: SessionGen,
        page: stage0::Stage0PageIndex,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        let Phase::Armed {
            source,
            version,
            mut served,
        } = self.phase
        else {
            return false;
        };
        served.mark(page);
        self.phase = Phase::Armed {
            source,
            version,
            served,
        };
        true
    }
}

#[cfg(test)]
mod tests;
