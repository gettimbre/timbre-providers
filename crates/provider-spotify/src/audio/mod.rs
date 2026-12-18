//! Audio sources and the header-sliced, 256 KiB chunked random-access reader.
//!
//! Spotify Ogg Vorbis files carry a 167-byte (`0xa7`) proprietary prefix before
//! the first `OggS` page. The plugin exposes `file_size - 167` bytes and maps a
//! logical offset `o` to file offset `o + 167`.

pub(crate) mod http_source;
#[cfg(feature = "librespot")]
mod librespot_meta;
#[cfg(feature = "librespot")]
pub(crate) mod librespot_source;

use crate::codes;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use timbre_provider_sdk::PluginError;

pub(crate) const SPOTIFY_HEADER_LEN: u64 = 167;
pub(crate) const CHUNK_LEN: u64 = 256 * 1024;
const CACHED_CHUNKS: usize = 4;

/// Decrypted random access to one audio file.
pub(crate) trait AudioHandle: Send + Sync {
    fn file_size(&self) -> u64;
    fn format_id(&self) -> &'static str;
    fn bitrate_kbps(&self) -> u32;
    fn duration_ms(&self) -> Option<u64> {
        None
    }
    /// Fill `buf` from `pos`; short only at end of file.
    fn read_at(&self, pos: u64, buf: &mut [u8]) -> Result<usize, PluginError>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RadioBatch {
    pub(crate) track_ids: Vec<String>,
    pub(crate) next_page_uri: Option<String>,
}

pub(crate) fn is_safe_radio_next(uri: &str) -> bool {
    (uri.starts_with("hm://radio-apollo/v3/") || uri.starts_with("/radio-apollo/v3/"))
        && uri.len() <= 512
        && !uri.contains("..")
        && !uri.contains('|')
        && !uri.contains('\\')
        && uri.bytes().all(|b| b.is_ascii_graphic())
}

pub(crate) fn parse_track_uri(raw: &str) -> Option<String> {
    let id = raw.strip_prefix("spotify:track:").unwrap_or(raw);
    ((1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| id.to_owned())
}

pub(crate) fn parse_radio_batch(v: &serde_json::Value) -> RadioBatch {
    let track_ids = v
        .get("tracks")
        .and_then(serde_json::Value::as_array)
        .map_or_else(Vec::new, |arr| {
            arr.iter()
                .filter_map(|entry| {
                    entry
                        .get("uri")
                        .or_else(|| entry.get("id"))
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| entry.as_str())
                        .and_then(parse_track_uri)
                })
                .collect()
        });
    let next_page_uri = v
        .get("next_page_url")
        .or_else(|| v.get("next_page_uri"))
        .and_then(serde_json::Value::as_str)
        .filter(|u| is_safe_radio_next(u))
        .map(str::to_owned);
    RadioBatch {
        track_ids,
        next_page_uri,
    }
}

pub(crate) trait AudioSource: Send + Sync {
    fn open(
        &self,
        account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<Arc<dyn AudioHandle>, PluginError>;

    /// Spotify user id behind `access_token`, resolved without the Web API.
    fn user_id(&self, access_token: &str) -> Result<String, PluginError>;

    /// Track metadata without the Web API.
    fn track_meta(
        &self,
        account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<crate::model::Track, PluginError>;

    fn apollo_station(
        &self,
        account_id: &str,
        access_token: &str,
        context_uri: &str,
        count: usize,
        prev_tracks: &[String],
    ) -> Result<RadioBatch, PluginError>;

    fn radio_next_page(
        &self,
        account_id: &str,
        access_token: &str,
        next_page_uri: &str,
    ) -> Result<RadioBatch, PluginError>;

    fn radio_for_track(
        &self,
        account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<Option<String>, PluginError>;

    fn playlist_track_ids(
        &self,
        account_id: &str,
        access_token: &str,
        playlist_id: &str,
    ) -> Result<Vec<String>, PluginError>;
}

pub(crate) struct SlicedReader {
    handle: Arc<dyn AudioHandle>,
    chunks: Mutex<VecDeque<(u64, Arc<Vec<u8>>)>>,
}

impl SlicedReader {
    pub(crate) fn new(handle: Arc<dyn AudioHandle>) -> Result<Self, PluginError> {
        let reader = Self {
            handle,
            chunks: Mutex::new(VecDeque::new()),
        };
        if reader.handle.file_size() < SPOTIFY_HEADER_LEN + 4 {
            return Err(bad_container("file shorter than the Spotify Ogg prefix"));
        }
        let magic = reader.chunk(0)?;
        let at = usize::try_from(SPOTIFY_HEADER_LEN).unwrap_or(usize::MAX);
        if magic.get(at..at + 4) != Some(b"OggS".as_slice()) {
            return Err(bad_container("no OggS page after the 167-byte prefix"));
        }
        Ok(reader)
    }

    pub(crate) fn handle(&self) -> &Arc<dyn AudioHandle> {
        &self.handle
    }

    pub(crate) fn logical_size(&self) -> u64 {
        self.handle.file_size() - SPOTIFY_HEADER_LEN
    }

    /// Stream logical `[offset, offset + len)` to `sink` piecewise without
    /// holding more than `CACHED_CHUNKS` chunks.
    pub(crate) fn read_logical<F>(
        &self,
        offset: u64,
        len: u64,
        mut sink: F,
    ) -> Result<(), PluginError>
    where
        F: FnMut(&[u8]) -> Result<(), PluginError>,
    {
        let end = offset.saturating_add(len).min(self.logical_size());
        let mut pos = offset.saturating_add(SPOTIFY_HEADER_LEN);
        let file_end = end.saturating_add(SPOTIFY_HEADER_LEN);
        while pos < file_end {
            let idx = pos / CHUNK_LEN;
            let chunk = self.chunk(idx)?;
            let from = usize::try_from(pos - idx * CHUNK_LEN).unwrap_or(usize::MAX);
            let upto = usize::try_from((file_end - idx * CHUNK_LEN).min(CHUNK_LEN)).unwrap_or(0);
            let piece = chunk
                .get(from..upto.min(chunk.len()))
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    PluginError::new(codes::UPSTREAM_SHORT_BODY, "audio ended early", true)
                        .with_status(502)
                })?;
            sink(piece)?;
            pos += u64::try_from(piece.len()).unwrap_or(0);
        }
        Ok(())
    }

    fn chunk(&self, idx: u64) -> Result<Arc<Vec<u8>>, PluginError> {
        if let Some(hit) = self
            .lock()
            .iter()
            .find(|(i, _)| *i == idx)
            .map(|(_, c)| Arc::clone(c))
        {
            return Ok(hit);
        }
        let start = idx * CHUNK_LEN;
        let len = CHUNK_LEN.min(self.handle.file_size().saturating_sub(start));
        let mut buf = vec![0_u8; usize::try_from(len).unwrap_or(0)];
        let got = self.handle.read_at(start, &mut buf)?;
        buf.truncate(got);
        let chunk = Arc::new(buf);
        let mut cache = self.lock();
        if cache.len() >= CACHED_CHUNKS {
            cache.pop_front();
        }
        cache.push_back((idx, Arc::clone(&chunk)));
        Ok(chunk)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(u64, Arc<Vec<u8>>)>> {
        self.chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn bad_container(msg: &str) -> PluginError {
    PluginError::new(codes::UPSTREAM_BAD_CONTAINER, msg.to_owned(), false).with_status(502)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MemHandle {
        data: Vec<u8>,
        reads: AtomicUsize,
    }

    impl AudioHandle for MemHandle {
        fn file_size(&self) -> u64 {
            u64::try_from(self.data.len()).unwrap_or(0)
        }
        fn format_id(&self) -> &'static str {
            "ogg_vorbis_320"
        }
        fn bitrate_kbps(&self) -> u32 {
            320
        }
        fn read_at(&self, pos: u64, buf: &mut [u8]) -> Result<usize, PluginError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            assert_eq!(pos % CHUNK_LEN, 0, "reads must be chunk aligned");
            let start = usize::try_from(pos).unwrap_or(usize::MAX);
            let src = self.data.get(start..).unwrap_or_default();
            let n = src.len().min(buf.len());
            buf.get_mut(..n)
                .unwrap_or_default()
                .copy_from_slice(src.get(..n).unwrap_or_default());
            Ok(n)
        }
    }

    /// 167-byte prefix + `OggS` pages of a deterministic pattern, ~3.3 chunks.
    fn synthetic_ogg(len: usize) -> Vec<u8> {
        let mut d: Vec<u8> = (0..len)
            .map(|i| u8::try_from((i * 7 + i / 251) % 256).unwrap_or(0))
            .collect();
        if let Some(p) = d.get_mut(167..171) {
            p.copy_from_slice(b"OggS");
        }
        d
    }

    fn reader(len: usize) -> Result<(SlicedReader, Arc<MemHandle>, Vec<u8>), PluginError> {
        let data = synthetic_ogg(len);
        let mem = Arc::new(MemHandle {
            data: data.clone(),
            reads: AtomicUsize::new(0),
        });
        let handle: Arc<dyn AudioHandle> = mem.clone();
        Ok((SlicedReader::new(handle)?, mem, data))
    }

    fn collect(r: &SlicedReader, off: u64, len: u64) -> Result<Vec<u8>, PluginError> {
        let mut out = Vec::new();
        r.read_logical(off, len, |p| {
            out.extend_from_slice(p);
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn slice_skips_167_byte_prefix_and_size_is_reduced() -> Result<(), PluginError> {
        let (r, _, data) = reader(870_000)?;
        assert_eq!(r.logical_size(), 870_000 - 167);
        assert_eq!(collect(&r, 0, 4)?, b"OggS");
        let all = collect(&r, 0, u64::MAX)?;
        assert_eq!(Some(all.as_slice()), data.get(167..));
        Ok(())
    }

    #[test]
    fn ranges_across_256k_chunk_boundaries_are_byte_exact() -> Result<(), PluginError> {
        let (r, _, data) = reader(870_000)?;
        let chunk = usize::try_from(CHUNK_LEN).unwrap_or(0);
        let edges = [
            0,
            1,
            chunk - 167 - 1,
            chunk - 167,
            chunk - 167 + 1,
            2 * chunk - 170,
            3 * chunk - 167,
            869_000,
        ];
        for &start in &edges {
            for len in [1_usize, 3, 4_096, 100_000, 300_000] {
                let got = collect(&r, start as u64, len as u64)?;
                let lo = start + 167;
                let hi = (lo + len).min(data.len());
                assert_eq!(
                    Some(got.as_slice()),
                    data.get(lo..hi),
                    "start {start} len {len}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn chunk_cache_bounds_upstream_reads() -> Result<(), PluginError> {
        let (r, mem, _) = reader(870_000)?;
        let base = mem.reads.load(Ordering::Relaxed);
        collect(&r, 1_000, 10)?;
        collect(&r, 2_000, 10)?;
        assert_eq!(
            mem.reads.load(Ordering::Relaxed),
            base,
            "chunk 0 stays cached"
        );
        collect(&r, 0, u64::MAX)?;
        assert_eq!(mem.reads.load(Ordering::Relaxed), base + 3);
        Ok(())
    }

    #[test]
    fn rejects_non_ogg_payload() {
        let mem: Arc<dyn AudioHandle> = Arc::new(MemHandle {
            data: vec![0; 4_000],
            reads: AtomicUsize::new(0),
        });
        assert_eq!(
            SlicedReader::new(mem).err().map(|e| e.code),
            Some("upstream.bad_container".into())
        );
    }
}
