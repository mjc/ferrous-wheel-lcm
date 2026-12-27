use super::*;

/// Package a slot-specific binary, binding the vector address and version.
pub fn image(key: &Key, slot: u8, version: u32, app: &[u8]) -> Option<[u8; SLOT]> {
    if slot > 1 || app.len() > BODY || !provisioned(key) {
        return None;
    }
    let mut out = [0xff; SLOT];
    let (body, meta) = out.split_at_mut(BODY);
    body[..app.len()].copy_from_slice(app);
    meta[..8].copy_from_slice(MAGIC);
    meta[8..12].copy_from_slice(&base(slot).to_le_bytes());
    meta[12..16].copy_from_slice(&version.to_le_bytes());
    meta[16..20].copy_from_slice(&(app.len() as u32).to_le_bytes());
    let tag = mac(key, &meta[..20], body).finalize().into_bytes();
    meta[20..52].copy_from_slice(&tag);
    verify(key, slot, body, meta)?;
    Some(out)
}

/// Reply only to a matching loader poll. An empty reply means the loader
/// reported the expected version after readback.
pub fn reply(
    key: &Key,
    images: &Slots,
    r: &[u8; REQUEST],
) -> Result<Option<[u8; RESPONSE]>, &'static str> {
    if !valid(r) || r[2..7] != PREFIX || r[7] > 1 {
        return Err("invalid loader request");
    }
    let slot = r[7];
    let page = r[8];
    let app = &images[usize::from(slot)];
    let meta = &app[BODY..];
    let new = verify(key, slot, &app[..BODY], meta).ok_or("invalid image")?;
    let current = number(&r[9..]);
    if page == DONE && current == new {
        return Ok(None);
    }
    if page > MANIFEST || new <= current {
        return Err("wrong page or non-increasing version");
    }
    let mut out = [0; RESPONSE];
    out[2..13].copy_from_slice(&r[2..13]);
    let offset = usize::from(page) * PAGE;
    out[13..141].copy_from_slice(&app[offset..offset + PAGE]);
    let context = if page == MANIFEST {
        &[][..]
    } else {
        &meta[20..52]
    };
    let tag = mac(key, &out[2..141], context).finalize().into_bytes();
    out[141..173].copy_from_slice(&tag);
    seal(&mut out);
    Ok(Some(out))
}
