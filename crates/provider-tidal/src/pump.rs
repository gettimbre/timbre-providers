//! Byte-range planning over the concatenated stream parts and the chunked
//! copy from a media response into the host data stream.

use crate::codes;
use crate::stream::Resolved;
use std::io::Read as _;
use timbre_provider_sdk::{DataWriter, PluginError};
use ureq::http::Response;

const CHUNK: usize = 64 * 1024;

/// Byte ranges per part covering `[offset, offset + len)` of the concatenation.
pub(crate) fn plan(r: &Resolved, offset: u64, len: u64) -> Vec<(String, u64, u64)> {
    let (mut out, mut base) = (Vec::new(), 0_u64);
    let stop = offset + len;
    for (url, size) in &r.parts {
        let size = size.unwrap_or(0);
        let (lo, hi) = (base, base + size);
        if hi > offset && lo < stop && size > 0 {
            let s = offset.max(lo) - lo;
            let e = stop.min(hi) - lo - 1;
            out.push((url.clone(), s, e));
        }
        base = hi;
    }
    out
}

pub(crate) fn pump(
    resp: Response<ureq::Body>,
    skip: u64,
    len: u64,
    writer: &mut DataWriter,
) -> Result<(), PluginError> {
    let body_err =
        || PluginError::new(codes::UPSTREAM_BODY, "media read failed", true).with_status(502);
    let short = || {
        PluginError::new(codes::UPSTREAM_SHORT_BODY, "media body ended early", true)
            .with_status(502)
    };
    let mut reader = resp.into_body().into_reader();
    if skip > 0
        && std::io::copy(&mut (&mut reader).take(skip), &mut std::io::sink())
            .map_err(|_| body_err())?
            < skip
    {
        return Err(short());
    }
    let mut buf = vec![0_u8; CHUNK];
    let mut remaining = len;
    while remaining > 0 {
        if writer.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let want = usize::try_from(remaining).unwrap_or(CHUNK).min(CHUNK);
        let slot = buf
            .get_mut(..want)
            .ok_or_else(|| PluginError::internal("chunk bounds"))?;
        let n = reader.read(slot).map_err(|_| body_err())?;
        if n == 0 {
            return Err(short());
        }
        writer.write_chunk(
            slot.get(..n)
                .ok_or_else(|| PluginError::internal("chunk bounds"))?,
        )?;
        remaining = remaining.saturating_sub(u64::try_from(n).unwrap_or(remaining));
    }
    Ok(())
}
