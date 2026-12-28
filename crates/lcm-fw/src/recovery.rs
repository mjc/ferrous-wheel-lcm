//! PintV bench loader. All images have fixed-size padded bodies and a final
//! manifest page. Only the inactive slot may change during a transfer.
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The first 8 KiB hold the loader and its provisioned key.
pub const BASE: u32 = 0x0800_2000;
/// Size of each of the two independently linked slots.
pub const SLOT: usize = 4096;
/// One HK32F030M erase page.
pub const PAGE: usize = 128;
/// Maximum application bytes including vectors.
pub const BODY: usize = SLOT - PAGE;
/// Last 32 bytes of the loader, provisioned by the owner at initial install.
pub const KEY_OFFSET: usize = 8192 - 32;
/// Short VESC packet with a dedicated maintenance payload.
pub const REQUEST: usize = 16;
/// Reply echoes the request payload and adds a page and authentication tag.
pub const RESPONSE: usize = REQUEST + PAGE + 32;
const MANIFEST: u8 = (BODY / PAGE) as u8;
// Keep only the authenticated fields in RAM between polls. Rebuild the
// canonical erased padding only when committing the last page.
const HEADER: usize = 52;
const DONE: u8 = 0xff;
const PREFIX: [u8; 5] = [36, 0xf5, b'P', b'V', 1];
const MAGIC: &[u8; 8] = b"PINTV001";

type Auth = Hmac<Sha256>;
/// Device-specific HMAC key. Never transmit it on UART.
pub type Key = [u8; 32];
/// Page-aligned contents of both application slots.
pub type Slots = [[u8; SLOT]; 2];

fn number(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}
fn base(slot: u8) -> u32 {
    BASE + u32::from(slot) * SLOT as u32
}

#[inline(always)]
fn mac(key: &Key, first: &[u8], second: &[u8]) -> Auth {
    let mut h = Auth::new_from_slice(key).unwrap();
    h.update(first);
    h.update(second);
    h
}

#[inline(never)]
fn authenticated(key: &Key, first: &[u8], second: &[u8], tag: &[u8]) -> bool {
    mac(key, first, second).verify_slice(tag).is_ok()
}

/// Reject unprovisioned loaders.
pub fn provisioned(key: &Key) -> bool {
    // Also reject the erased-byte pattern declared in HKMicroChip DFP 1.0.17.
    key != &[0xff; 32] && key != &[0; 32] && key != &[0xaa; 32]
}

fn header(slot: u8, meta: &[u8]) -> Option<u32> {
    let size = number(&meta[16..]);
    let version = number(&meta[12..]);
    (&meta[..8] == MAGIC
        && number(&meta[8..]) == base(slot)
        && (194..=BODY as u32).contains(&size)
        && version != 0)
        .then_some(version)
}

#[inline(never)]
fn verify(key: &Key, slot: u8, body: &[u8], meta: &[u8]) -> Option<u32> {
    let version = header(slot, meta)?;
    let reset = number(&body[4..]);
    if number(body) != 0x2000_0800
        || reset & 1 == 0
        || !(base(slot) + 192..base(slot) + number(&meta[16..])).contains(&(reset & !1))
    {
        return None;
    }
    if !authenticated(key, &meta[..20], body, &meta[20..52]) {
        return None;
    }
    Some(version)
}

/// Choose the newest complete authenticated image. Always recheck at reset.
pub fn selected(key: &Key, slots: &Slots) -> Option<(u8, u32)> {
    if !provisioned(key) {
        return None;
    }
    let mut best = None;
    for i in [0u8, 1] {
        let (body, meta) = slots[usize::from(i)].split_at(BODY);
        if let Some(version) = verify(key, i, body, meta)
            && best.is_none_or(|(_, v)| version > v)
        {
            best = Some((i, version))
        }
    }
    best
}

fn seal(frame: &mut [u8]) {
    let end = frame.len() - 3;
    frame[0] = 2;
    frame[1] = (end - 2) as u8;
    let [hi, lo] = lcm_core::crc(&frame[2..end]).to_be_bytes();
    frame[end..].copy_from_slice(&[hi, lo, 3]);
}

fn valid(frame: &[u8]) -> bool {
    let end = frame.len() - 3;
    frame[0] == 2
        && usize::from(frame[1]) == end - 2
        && frame[end + 2] == 3
        && lcm_core::crc(&frame[2..end]) == u16::from_be_bytes([frame[end], frame[end + 1]])
}

/// Physical storage with no operation for erasing a whole chip.
pub trait Storage {
    /// Borrow the two application slots only while the flash is idle.
    fn slots(&self) -> &Slots;
    /// Replace one page, failing on write or readback errors.
    fn replace(&mut self, slot: u8, page: u8, data: &[u8; PAGE]) -> bool;
}

/// One maintenance session. The loader requests the manifest before any writes.
pub struct Transfer {
    slot: u8,
    version: u32,
    page: u8,
    meta: [u8; HEADER],
}

/// A damaged frame is retryable. Storage failures require re-selection at reset.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Ignore the bad response and repeat the current request.
    Retry,
    /// Ask for the next page.
    Next,
    /// Verified the new image in flash.
    Installed,
    /// Flash or image verification failed.
    Failed,
}

#[inline(never)]
fn commit(flash: &mut impl Storage, slot: u8, meta: &[u8; HEADER]) -> bool {
    let mut page = [0xff; PAGE];
    page[..HEADER].copy_from_slice(meta);
    flash.replace(slot, MANIFEST, &page)
}

impl Transfer {
    /// Call once after physical maintenance authorization.
    pub fn start(key: &Key, slots: &Slots) -> Option<Self> {
        if !provisioned(key) {
            return None;
        }
        let (active, version) = selected(key, slots).unwrap_or((1, 0));
        Some(Self {
            slot: active ^ 1,
            version,
            page: MANIFEST,
            meta: [0; HEADER],
        })
    }

    /// Poll for the next authenticated page, or announce the installed version.
    pub fn request(&self) -> [u8; REQUEST] {
        let mut r = [0; REQUEST];
        r[2..7].copy_from_slice(&PREFIX);
        r[7] = self.slot;
        r[8] = self.page;
        r[9..13].copy_from_slice(&self.version.to_le_bytes());
        seal(&mut r);
        r
    }

    /// Check the current slot, version, page and HMAC before touching flash.
    pub fn accept(&mut self, key: &Key, flash: &mut impl Storage, frame: &[u8; RESPONSE]) -> Step {
        if self.page == DONE || !valid(frame) || frame[2..13] != self.request()[2..13] {
            return Step::Retry;
        }
        let context = if self.page == MANIFEST {
            &[][..]
        } else {
            &self.meta[20..52]
        };
        if !authenticated(key, &frame[2..141], context, &frame[141..173]) {
            return Step::Retry;
        }
        let data: &[u8; PAGE] = frame[13..141].try_into().unwrap();
        if self.page == MANIFEST {
            if header(self.slot, data).is_none_or(|v| v <= self.version) {
                return Step::Retry;
            }
            self.meta.copy_from_slice(&data[..HEADER]);
            self.page = 0;
            return Step::Next;
        }
        if !flash.replace(self.slot, self.page, data) {
            return Step::Failed;
        }
        self.page += 1;
        if self.page < MANIFEST {
            return Step::Next;
        }
        let body = &flash.slots()[usize::from(self.slot)][..BODY];
        let Some(version) = verify(key, self.slot, body, &self.meta) else {
            return Step::Failed;
        };
        if !commit(flash, self.slot, &self.meta)
            || selected(key, flash.slots()) != Some((self.slot, version))
        {
            return Step::Failed;
        }
        self.version = version;
        self.page = DONE;
        Step::Installed
    }
}

#[cfg(not(target_os = "none"))]
mod host;
#[cfg(not(target_os = "none"))]
pub use host::{SendStep, Sender, image, reply};
#[cfg(test)]
mod tests;
