//! Ranged-HTTP audio source (`TIMBRE_SPOTIFY_AUDIO_BASE`, read only with the
//! `mock-endpoints` feature) serving already decrypted files at
//! `{base}/{track_id}`, in place of a librespot session.

use super::{AudioHandle, AudioSource};
use crate::codes;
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
        401 => unavailable(
            codes::AUTH_UNAUTHORIZED,
            "audio session rejected the token",
            401,
        ),
        402 => unavailable(
            codes::UNAVAILABLE_PREVIEW_ONLY,
            "Spotify Premium is required for full-length playback",
            409,
        ),
        404 | 410 => unavailable(
            codes::UNAVAILABLE_REMOVED,
            "track has no playable audio file",
            409,
        ),
        415 => unavailable(
            codes::UNAVAILABLE_DRM,
            "only non-Vorbis (DRM) formats are offered",
            409,
        ),
        451 => unavailable(
            codes::UNAVAILABLE_GEO,
            "track is not available in this region",
            451,
        ),
        other => PluginError::new(
            codes::UPSTREAM_HTTP,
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
                codes::upstream(
                    codes::UPSTREAM_TRANSPORT,
                    "audio host did not answer",
                    e,
                    true,
                )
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
                PluginError::new(codes::UPSTREAM_SIZE_UNKNOWN, "no Content-Range total", true)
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
                codes::upstream(
                    codes::UPSTREAM_TRANSPORT,
                    "audio host did not answer",
                    e,
                    true,
                )
            })?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(status_to_error(status));
        }
        resp.body_mut().read_json().map_err(|e| {
            codes::upstream(
                codes::UPSTREAM_DECODE,
                "audio host sent unreadable metadata",
                e,
                false,
            )
        })
    }

    fn user_id(&self, access_token: &str) -> Result<String, PluginError> {
        let mut resp = self
            .agent
            .get(&format!("{}/username", self.base))
            .header("Authorization", &format!("Bearer {access_token}"))
            .call()
            .map_err(|e| {
                codes::upstream(
                    codes::UPSTREAM_TRANSPORT,
                    "audio host did not answer",
                    e,
                    true,
                )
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

    fn apollo_station(
        &self,
        _account_id: &str,
        access_token: &str,
        context_uri: &str,
        count: usize,
        prev_tracks: &[String],
    ) -> Result<super::RadioBatch, PluginError> {
        let mut url = url::Url::parse(&format!("{}/radio", self.base))
            .map_err(|_| PluginError::internal("invalid audio base"))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("uri", context_uri);
            q.append_pair("count", &count.to_string());
            if !prev_tracks.is_empty() {
                q.append_pair("prev", &prev_tracks.join(","));
            }
        }
        let val = self.get_json(url.as_str(), access_token)?;
        Ok(super::parse_radio_batch(&val))
    }

    fn radio_next_page(
        &self,
        _account_id: &str,
        access_token: &str,
        next_page_uri: &str,
    ) -> Result<super::RadioBatch, PluginError> {
        if !super::is_safe_radio_next(next_page_uri) {
            return Err(PluginError::invalid_request("invalid radio next_page_uri"));
        }
        let mut url = url::Url::parse(&format!("{}/radio/next", self.base))
            .map_err(|_| PluginError::internal("invalid audio base"))?;
        url.query_pairs_mut().append_pair("uri", next_page_uri);
        let val = self.get_json(url.as_str(), access_token)?;
        Ok(super::parse_radio_batch(&val))
    }

    fn radio_for_track(
        &self,
        _account_id: &str,
        access_token: &str,
        track_id: &str,
    ) -> Result<Option<String>, PluginError> {
        let val = self.get_json(
            &format!("{}/radio/track/{track_id}", self.base),
            access_token,
        )?;
        let id = val
            .pointer("/mediaItems/0/uri")
            .and_then(serde_json::Value::as_str)
            .and_then(|u| u.strip_prefix("spotify:playlist:"))
            .map(str::to_owned);
        Ok(id)
    }

    fn playlist_track_ids(
        &self,
        _account_id: &str,
        access_token: &str,
        playlist_id: &str,
    ) -> Result<Vec<String>, PluginError> {
        let val = self.get_json(
            &format!("{}/playlist/{playlist_id}", self.base),
            access_token,
        )?;
        let ids = val
            .get("track_ids")
            .and_then(serde_json::Value::as_array)
            .map_or_else(Vec::new, |arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(super::parse_track_uri)
                    .collect()
            });
        Ok(ids)
    }
}

impl HttpSource {
    fn get_json(&self, url: &str, access_token: &str) -> Result<serde_json::Value, PluginError> {
        let mut resp = self
            .agent
            .get(url)
            .header("Authorization", &format!("Bearer {access_token}"))
            .call()
            .map_err(|e| {
                codes::upstream(
                    codes::UPSTREAM_TRANSPORT,
                    "audio host did not answer",
                    e,
                    true,
                )
            })?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(status_to_error(status));
        }
        resp.body_mut().read_json().map_err(|e| {
            codes::upstream(
                codes::UPSTREAM_DECODE,
                "audio host sent unreadable JSON",
                e,
                false,
            )
        })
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
                codes::upstream(codes::UPSTREAM_BODY, "audio body was cut off", e, true)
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
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::time::Duration;

    /// Answers each connection with a 206 whose body trickles in 12 pieces
    /// 250 ms apart.
    fn trickle_server(body: Vec<u8>, conns: usize) -> Result<String, std::io::Error> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        std::thread::spawn(move || {
            for stream in listener.incoming().take(conns) {
                let Ok(mut s) = stream else { continue };
                let body = body.clone();
                std::thread::spawn(move || {
                    let mut head = [0_u8; 4096];
                    let _ = s.read(&mut head);
                    let total = body.len();
                    let _ = write!(
                        s,
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {total}\r\n\
                         Content-Range: bytes 0-{}/{total}\r\nConnection: close\r\n\r\n",
                        total - 1
                    );
                    for piece in body.chunks(total.div_ceil(12)) {
                        let _ = s.write_all(piece);
                        let _ = s.flush();
                        std::thread::sleep(Duration::from_millis(250));
                    }
                });
            }
        });
        Ok(format!("http://{addr}/t"))
    }

    fn handle(agent: Agent, url: String, size: u64) -> HttpHandle {
        HttpHandle {
            agent,
            url,
            token: String::new(),
            size,
        }
    }

    #[test]
    fn slow_media_body_outlives_the_api_timeout() -> Result<(), std::io::Error> {
        let body = vec![7_u8; 12_000];
        let url = trickle_server(body.clone(), 2)?;
        let api: Agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(1)))
            .http_status_as_error(false)
            .build()
            .into();
        let mut buf = vec![0_u8; body.len()];
        let size = body.len() as u64;
        assert!(
            handle(api, url.clone(), size).read_at(0, &mut buf).is_err(),
            "the API agent should give up on a 3 s body"
        );
        let media = crate::client::media_agent(None, Duration::from_secs(2));
        let got = handle(media, url, size).read_at(0, &mut buf);
        assert_eq!(got.map_err(|e| e.message), Ok(body.len()));
        assert_eq!(buf, body);
        Ok(())
    }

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
