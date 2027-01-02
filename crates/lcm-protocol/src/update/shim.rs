//! Structural validation of the immutable Stage-0 shim image.

use core::fmt;

use hk32f030m::{INITIAL_MSP, SHIM_VECTORS_LEN};

use super::layout::{SHIM_BASE, SHIM_MARKER, SHIM_SIZE};

const SHIM_CODE_OFFSET: usize = SHIM_VECTORS_LEN + SHIM_MARKER.len();
const THUMB_HALFWORD_LEN: usize = 2;
const MIN_SHIM_LEN: usize = SHIM_CODE_OFFSET + THUMB_HALFWORD_LEN;

/// Structural validation failure for a Stage-0 shim image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShimImageError {
    /// The image cannot fit the shim slot or lacks a complete first Thumb halfword.
    InvalidLength {
        /// Actual image length in bytes.
        len: usize,
    },
    /// The shim identity marker does not match.
    MarkerMismatch,
    /// The first vector contains the wrong initial stack pointer.
    InvalidInitialMsp {
        /// Initial main stack pointer recorded in the image.
        actual: u32,
    },
    /// A handler vector lacks the Thumb bit or points outside the executable bytes.
    InvalidVector {
        /// Zero-based vector index (`1` is reset).
        index: usize,
        /// Raw vector value, including the Thumb bit.
        value: u32,
        /// Address of the first executable halfword.
        code_start: u32,
        /// Inclusive upper bound for the address of a complete executable halfword.
        code_end: u32,
    },
}

impl fmt::Display for ShimImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidLength { len } => write!(
                f,
                "shim must contain {MIN_SHIM_LEN}..={SHIM_SIZE} bytes (got {len})"
            ),
            Self::MarkerMismatch => write!(f, "shim marker mismatch at offset {SHIM_VECTORS_LEN}"),
            Self::InvalidInitialMsp { actual } => write!(
                f,
                "invalid shim initial MSP {actual:#010x}, expected {INITIAL_MSP:#010x}"
            ),
            Self::InvalidVector {
                index,
                value,
                code_start,
                code_end,
            } => write!(
                f,
                "invalid shim vector entry {index} ({value:#010x}, expected Thumb in {code_start:#010x}..={code_end:#010x})"
            ),
        }
    }
}

impl core::error::Error for ShimImageError {}

/// Check image size, the identity marker, the initial MSP, and all 15 handler vectors.
///
/// # Errors
///
/// Returns the first structural failure. Each handler must be a Thumb pointer whose
/// target starts after the marker and leaves room for a complete halfword.
pub fn validate_shim_image(bytes: &[u8]) -> Result<(), ShimImageError> {
    let len = bytes.len();
    let length_error = ShimImageError::InvalidLength { len };
    if len > SHIM_SIZE {
        return Err(length_error);
    }
    let Some(prefix) = bytes.first_chunk::<MIN_SHIM_LEN>() else {
        return Err(length_error);
    };

    // Compare bytes individually so Cortex-M0 does not need an unaligned word load.
    let marker = &prefix[SHIM_VECTORS_LEN..SHIM_CODE_OFFSET];
    for (offset, &expected) in SHIM_MARKER.iter().enumerate() {
        if marker[offset] != expected {
            return Err(ShimImageError::MarkerMismatch);
        }
    }

    let (vectors, _) = prefix[..SHIM_VECTORS_LEN].as_chunks::<4>();
    let actual = read_vector(&vectors[0]);
    if actual != INITIAL_MSP {
        return Err(ShimImageError::InvalidInitialMsp { actual });
    }

    let code_start = SHIM_BASE + u32::try_from(SHIM_CODE_OFFSET).map_err(|_| length_error)?;
    let code_end = SHIM_BASE + u32::try_from(len - THUMB_HALFWORD_LEN).map_err(|_| length_error)?;
    for (index, handler) in vectors[1..].iter().enumerate() {
        let value = read_vector(handler);
        let target = value & !1;
        if value & 1 == 0 || !(code_start..=code_end).contains(&target) {
            return Err(ShimImageError::InvalidVector {
                index: index + 1,
                value,
                code_start,
                code_end,
            });
        }
    }
    Ok(())
}

#[inline]
fn read_vector(bytes: &[u8; 4]) -> u32 {
    // Embedded images can be byte-aligned. Keep these reads byte-wise for Cortex-M0.
    u32::from_le_bytes([bytes[0], 0, 0, 0])
        | (u32::from_le_bytes([bytes[1], 0, 0, 0]) << 8)
        | (u32::from_le_bytes([bytes[2], 0, 0, 0]) << 16)
        | (u32::from_le_bytes([bytes[3], 0, 0, 0]) << 24)
}
