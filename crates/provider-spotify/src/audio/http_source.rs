//! Ranged-HTTP audio source (`TIMBRE_SPOTIFY_AUDIO_BASE`) serving already
//! decrypted files at `{base}/{track_id}`; used for local development and the
//! mock end-to-end suite in place of a librespot session.

use super::{AudioHandle, AudioSource};
use std::io::Read;
use std::sync::Arc;
use timbre_provider_sdk::PluginError;
use ureq::Agent;

pub(crate) struct HttpSource {
    agent: Agent,
    base: String,
}

struct HttpHandle {
    agent: Agent,
    url: String,
    token: String,
    size: u64,
}

impl HttpSource {
    pub(crate) fn new(agent: Agent, base: String) -> Self {
        Self { agent, base }
    }
}

pub(crate) fn status_to_error(status: u16) -> PluginError {
    let unavailable = |code: &str, msg: &str, http: u16| {
        PluginError::new(code, msg.to_owned(), false).with_status(http)
    };
    match status {
        401 => unavailable("auth.unauthorized", "audio session rejected the token", 401),
        402 => unavailable(
            "unavailable.preview_only",
            "Spotify Premium is required for full-length playback",
            409,
        ),
        404 | 410 => unavailable(
            "unavailable.removed",
            "track has no playable audio file",
            409,
        ),
        415 => unavailable(
            "unavailable.drm",
            "only non-Vorbis (DRM) formats are offered",
            409,
        ),
        451 => unavailable(
            "unavailable.geo",
            "track is not available in this region",
            451,
        ),
        other => PluginError::new(
            "upstream.http_error",
            format!("audio host returned HTTP {other}"),
            other >= 500,
        )
        .with_status(502),
    }
}

impl HttpHandle {
    fn get_range(
        &self,
        start: u64,
        end: u64,
    ) -> Result<(u16, ureq::http::Response<ureq::Body>), PluginError> {
        let resp = self
            .agent
            .get(&self.url)
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("Range", &format!("bytes={start}-{end}"))
            .call()
            .map_err(|e| {
                PluginError::new("upstream.transport", format!("audio fetch: {e}"), true)
                    .with_status(502)
            })?;
        Ok((resp.status().as_u16(), resp))
    }
}

impl AudioSource for HttpSource {
    fn open(
        &self,
        _account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<Arc<dyn AudioHandle>, PluginError> {
        let mut handle = HttpHandle {
            agent: self.agent.clone(),
            url: format!("{}/{track_id}", self.base),
            token: access_token.to_owned(),
            size: 0,
        };
        let (status, resp) = handle.get_range(0, 0)?;
        if status != 206 {
            return Err(status_to_error(status));
        }
        handle.size = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit('/').next())
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| {
                PluginError::new("upstream.size_unknown", "no Content-Range total", true)
                    .with_status(502)
            })?;
        Ok(Arc::new(handle))
    }

    fn track_meta(
        &self,
        _account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<crate::model::Track, PluginError> {
        let mut resp = self
            .agent
            .get(&format!("{}/meta/{track_id}", self.base))
            .header("Authorization", &format!("Bearer {access_token}"))
            .call()
            .map_err(|e| {
                PluginError::new("upstream.transport", format!("HTTP error: {e}"), true)
                    .with_status(502)
            })?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(status_to_error(status));
        }
        resp.body_mut().read_json().map_err(|e| {
            PluginError::new("upstream.invalid_json", format!("meta: {e}"), false).with_status(502)
        })
    }

    fn user_id(&self, access_token: &str) -> Result<String, PluginError> {
        let mut resp = self
            .agent
            .get(&format!("{}/username", self.base))
            .header("Authorization", &format!("Bearer {access_token}"))
            .call()
            .map_err(|e| {
                PluginError::new("upstream.transport", format!("HTTP error: {e}"), true)
                    .with_status(502)
            })?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(status_to_error(status));
        }
        let name = resp.body_mut().read_to_string().unwrap_or_default();
        let name = name.trim();
        if name.is_empty() {
            return Err(status_to_error(502));
        }
        Ok(name.to_owned())
    }
}

impl AudioHandle for HttpHandle {
    fn file_size(&self) -> u64 {
        self.size
    }

    fn format_id(&self) -> &'static str {
        "ogg_vorbis_320"
    }

    fn bitrate_kbps(&self) -> u32 {
        320
    }

    fn read_at(&self, pos: u64, buf: &mut [u8]) -> Result<usize, PluginError> {
        if buf.is_empty() || pos >= self.size {
            return Ok(0);
        }
        let len = u64::try_from(buf.len())
            .unwrap_or(u64::MAX)
            .min(self.size - pos);
        let (status, resp) = self.get_range(pos, pos + len - 1)?;
        if status != 206 {
            return Err(status_to_error(status));
        }
        let mut reader = resp.into_body().into_reader();
        let want = usize::try_from(len).unwrap_or(buf.len());
        let mut filled = 0;
        while filled < want {
            let slot = buf.get_mut(filled..want).unwrap_or_default();
            let n = reader.read(slot).map_err(|e| {
                PluginError::new("upstream.body", format!("audio read: {e}"), true).with_status(502)
            })?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        Ok(filled)
    }
}

#[cfg(test)]
mod tests {
    use super::status_to_error;

    #[test]
    fn audio_status_mapping() {
        let code = |s| status_to_error(s).code;
        assert_eq!(code(401), "auth.unauthorized");
        assert_eq!(code(402), "unavailable.preview_only");
        assert_eq!(code(404), "unavailable.removed");
        assert_eq!(code(415), "unavailable.drm");
        assert_eq!(code(451), "unavailable.geo");
        assert_eq!(status_to_error(451).status, 451);
        assert!(status_to_error(503).retryable);
    }
}
