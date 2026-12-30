//! Test images shared by the bridge and the simulated installer.
use lcm_protocol::update;
use std::sync::LazyLock;

pub fn valid_image(version: u32, fill: u8) -> [u8; update::APP_SLOT_SIZE] {
    let mut body = [fill; 256];
    body[..4].copy_from_slice(&0x2000_0800_u32.to_le_bytes());
    body[4..8].copy_from_slice(&(update::APP_BASE + 201).to_le_bytes());
    body[192..200].copy_from_slice(update::APP_MARKER);
    update::package_app(update::ImageVersion::try_new(version).unwrap(), &body).unwrap()
}

// Fallback images stand in for static flash. Reuse a bounded bank even
// when a property generates thousands of installs or shrinks a failure.
pub fn fallback(version: u8) -> &'static [u8; update::APP_SLOT_SIZE] {
    static IMAGES: LazyLock<[[u8; update::APP_SLOT_SIZE]; 5]> =
        LazyLock::new(|| [1u8, 2, 3, 4, 5].map(|v| valid_image(u32::from(v), v ^ 0xa5)));
    &IMAGES[usize::from(version - 1)]
}
