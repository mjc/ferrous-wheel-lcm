//! Latest complete Refloat frame. A stalled producer cannot hold the bar
//! indefinitely by repeating the same sequence number.

use lcm_core::anim::{BAR_PIXELS, scale_u8};

#[derive(Default)]
pub(in crate::app) struct PixelStream {
    sequence: Option<u8>,
    remaining_ms: u8,
    rgb: [u8; BAR_PIXELS * 3],
}

impl PixelStream {
    pub(in crate::app) fn observe(&mut self, body: Option<&[u8]>) {
        let Some((seq, rgb)) = body.and_then(lcm_core::decode_rgb_relay) else {
            *self = Self::default();
            return;
        };
        if self.sequence != Some(seq) {
            self.sequence = Some(seq);
            self.remaining_ms = 120;
            self.rgb = *rgb;
        }
    }

    pub(in crate::app) fn elapse(&mut self, ms: u8) {
        self.remaining_ms = self.remaining_ms.saturating_sub(ms);
    }

    pub(in crate::app) fn active(&self) -> bool {
        self.remaining_ms != 0
    }

    pub(super) fn paint(&self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        for (dst, src) in pixels.as_flattened_mut().iter_mut().zip(self.rgb) {
            *dst = scale_u8(src, intensity);
        }
    }
}
