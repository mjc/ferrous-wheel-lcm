//! Translate the animation history to the status bar's GRB wire order.

use lcm_core::anim::BAR_PIXELS;
use vesc_leds::{Grb, LedStrip};

/// Convert before the bitbang driver masks interrupts. The animation engine
/// keeps its RGB history for the next frame.
pub fn write<S: LedStrip>(strip: &mut S, pixels: &[[u8; 3]; BAR_PIXELS]) -> Result<(), S::Error> {
    let wire = pixels.map(|[r, g, b]| Grb::new(r, g, b));
    strip.write(&wire)
}

#[test]
fn status_bar_sends_one_grb_frame_without_modifying_animation_history() {
    struct Capture([u8; 30], usize);
    impl vesc_leds::LedStrip for Capture {
        type Error = core::convert::Infallible;
        fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
            self.0.copy_from_slice(bytes);
            self.1 += 1;
            Ok(())
        }
    }

    let mut rgb = [[0; 3]; BAR_PIXELS];
    rgb[0] = [1, 2, 3];
    rgb[9] = [4, 5, 6];
    let mut strip = Capture([0xff; 30], 0);
    let Ok(()) = write(&mut strip, &rgb);
    assert_eq!(strip.1, 1);
    assert_eq!(&strip.0[..3], &[2, 1, 3]);
    assert_eq!(&strip.0[3..27], &[0; 24]);
    assert_eq!(&strip.0[27..], &[5, 4, 6]);
    assert_eq!(rgb[0], [1, 2, 3]);
}
