//! Optional `yt-dlp` fallback for videos `InnerTube` will not hand out plainly
//! (signature-ciphered formats, bot walls). The child is started through
//! `timbre_provider_sdk::spawn`, so it lives inside the plugin's kill-on-close
//! job (Windows) or dies with the spawning thread (`PR_SET_PDEATHSIG`).

use crate::codes;
use crate::player::{Format, unavailable};
use serde_json::Value;
use std::io::{Read, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use timbre_provider_sdk::PluginError;

const POLL: Duration = Duration::from_millis(50);
const DEFAULT_SELECTOR: &str = "251/250/249/140/bestaudio";
const STDOUT_CAP: u64 = 4 * 1024 * 1024;
const STDERR_CAP: u64 = 64 * 1024;
const PROXY_VARS: [&str; 6] = [
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
];

pub(crate) struct YtDlp {
    bin: PathBuf,
    proxy: Option<String>,
    po_token: Option<String>,
    watch_base: String,
    timeout: Duration,
}

impl std::fmt::Debug for YtDlp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |o: &Option<String>| o.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("YtDlp")
            .field("bin", &self.bin)
            .field("proxy", &redact(&self.proxy))
            .field("po_token", &redact(&self.po_token))
            .field("watch_base", &self.watch_base)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Formats plus request headers the media host expects from this client.
pub(crate) struct Resolved {
    pub(crate) format: Format,
    pub(crate) headers: Vec<(String, String)>,
}

/// `TIMBRE_YTDLP_BIN` as a local path. A UNC or device path would make
/// Windows open, and so authenticate to, a remote share before the file is
/// even checked.
fn local_bin(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    let sep = |c: char| c == '/' || c == '\\';
    let mut chars = raw.chars();
    let double_sep = chars.next().is_some_and(sep) && chars.next().is_some_and(sep);
    if raw.is_empty() || double_sep || raw.starts_with(r"\??\") {
        return None;
    }
    Some(PathBuf::from(raw))
}

fn on_path(name: &str) -> Option<PathBuf> {
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&exe))
        .find(|p| p.is_file())
}

impl YtDlp {
    /// `TIMBRE_YTDLP_BIN`, else `yt-dlp` on `PATH`; `TIMBRE_YTM_YTDLP=off` disables.
    pub(crate) fn from_env(
        proxy: Option<String>,
        po_token: Option<String>,
        origin: &str,
    ) -> Option<Self> {
        if std::env::var("TIMBRE_YTM_YTDLP").is_ok_and(|v| v.trim() == "off") {
            return None;
        }
        let bin = std::env::var("TIMBRE_YTDLP_BIN")
            .ok()
            .and_then(|s| local_bin(&s))
            .filter(|p| p.is_file())
            .or_else(|| on_path("yt-dlp"))?;
        let timeout = std::env::var("TIMBRE_YTDLP_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .map_or(Duration::from_secs(45), Duration::from_secs);
        Some(Self {
            bin,
            proxy,
            po_token,
            watch_base: format!("{origin}/watch?v="),
            timeout,
        })
    }

    fn args(&self, video_id: &str, pin: Option<&str>) -> Vec<String> {
        let selector = pin
            .and_then(pinned_itag)
            .unwrap_or(DEFAULT_SELECTOR)
            .to_owned();
        let mut args: Vec<String> = [
            "-J",
            "--no-warnings",
            "--no-playlist",
            "--no-progress",
            "-f",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        args.push(selector);
        if self.po_token.is_some() {
            args.extend(["--config-locations".to_owned(), "-".to_owned()]);
        }
        args.extend(["--".to_owned(), format!("{}{video_id}", self.watch_base)]);
        args
    }

    /// Options read from stdin (`--config-locations -`). The PO token goes
    /// there: argv is visible to every local user.
    fn stdin_config(&self) -> Option<String> {
        self.po_token
            .as_deref()
            .map(|t| format!("--extractor-args \"youtube:po_token=web_music.gvs+{t}\"\n"))
    }

    /// The proxy goes through the child's environment: argv is visible to
    /// every local user and the URL may carry credentials.
    fn command(&self, video_id: &str, pin: Option<&str>) -> Command {
        let mut cmd = Command::new(&self.bin);
        let stdin = if self.po_token.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        cmd.args(self.args(video_id, pin))
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(p) = self.proxy.as_deref() {
            for var in PROXY_VARS {
                cmd.env(var, p);
            }
            cmd.env_remove("NO_PROXY").env_remove("no_proxy");
        }
        cmd
    }

    pub(crate) fn resolve(
        &self,
        video_id: &str,
        pin: Option<&str>,
    ) -> Result<Resolved, PluginError> {
        let mut cmd = self.command(video_id, pin);
        let config = self.stdin_config();
        let (status, stdout, stderr) = run(&mut cmd, config.as_deref(), self.timeout)?;
        if !status {
            return Err(classify_stderr(&stderr));
        }
        let v: Value = serde_json::from_slice(&stdout).map_err(|_| {
            PluginError::new(codes::UPSTREAM_YTDLP, "yt-dlp printed no JSON", true).with_status(502)
        })?;
        parse_output(&v).ok_or_else(|| {
            unavailable(
                codes::UNAVAILABLE_REMOVED,
                "yt-dlp found no audio-only format",
                409,
            )
        })
    }
}

/// A `variant` itag or one of our own format ids, as a `-f` itag. Anything
/// else is not handed to yt-dlp's selector syntax.
fn pinned_itag(pin: &str) -> Option<&str> {
    if !pin.is_empty() && pin.len() <= 4 && pin.bytes().all(|b| b.is_ascii_digit()) {
        return Some(pin);
    }
    match pin {
        "opus_webm_160" => Some("251"),
        "opus_webm_70" => Some("250"),
        "opus_webm_50" => Some("249"),
        "aac_m4a_256" => Some("141"),
        "aac_m4a_128" => Some("140"),
        "aac_m4a_48" => Some("139"),
        _ => None,
    }
}

/// Keeps the first `cap` bytes and discards the rest so the child never
/// blocks on a full pipe.
fn drain_bounded(mut r: impl Read, cap: u64) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = (&mut r).take(cap).read_to_end(&mut buf);
    let _ = std::io::copy(&mut r, &mut std::io::sink());
    buf
}

fn run(
    cmd: &mut Command,
    stdin: Option<&str>,
    timeout: Duration,
) -> Result<(bool, Vec<u8>, String), PluginError> {
    let spawn_err = |_: std::io::Error| {
        PluginError::new(codes::UPSTREAM_YTDLP, "cannot start yt-dlp", true).with_status(502)
    };
    let mut child = timbre_provider_sdk::spawn(cmd).map_err(spawn_err)?;
    // A few hundred bytes fit in the pipe buffer; dropping the handle is EOF.
    if let (Some(mut pipe), Some(text)) = (child.stdin.take(), stdin) {
        let _ = pipe.write_all(text.as_bytes());
    }
    let drain =
        |r: Box<dyn Read + Send>, cap: u64| std::thread::spawn(move || drain_bounded(r, cap));
    let out = child.stdout.take().map(|s| drain(Box::new(s), STDOUT_CAP));
    let err = child.stderr.take().map(|s| drain(Box::new(s), STDERR_CAP));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if started.elapsed() < timeout => std::thread::sleep(POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                for h in [out, err].into_iter().flatten() {
                    let _ = h.join();
                }
                return Err(PluginError::new(
                    codes::UPSTREAM_YTDLP_TIMEOUT,
                    "yt-dlp timed out",
                    true,
                )
                .with_status(504));
            }
        }
    };
    let stdout = out.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = err.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok((
        status,
        stdout,
        String::from_utf8_lossy(&stderr).into_owned(),
    ))
}

pub(crate) fn classify_stderr(stderr: &str) -> PluginError {
    let s = stderr.to_ascii_lowercase();
    if s.contains("country") || s.contains("geo") {
        unavailable(
            codes::UNAVAILABLE_GEO,
            "video is not available in this region",
            451,
        )
    } else if s.contains("premium") || s.contains("members-only") || s.contains("join this channel")
    {
        unavailable(
            codes::UNAVAILABLE_PREVIEW_ONLY,
            "video needs Premium or a membership",
            409,
        )
    } else if s.contains("sign in")
        || s.contains("age-restricted")
        || s.contains("confirm your age")
        || s.contains("inappropriate for some users")
        || s.contains("cookies")
    {
        unavailable(
            codes::AUTH_REQUIRED,
            "video needs a signed-in account (age or bot check)",
            401,
        )
    } else if s.contains("unavailable") || s.contains("removed") || s.contains("private video") {
        unavailable(
            codes::UNAVAILABLE_REMOVED,
            "video is unavailable or was removed",
            409,
        )
    } else {
        PluginError::new(
            codes::UPSTREAM_YTDLP,
            "yt-dlp failed to resolve the video",
            true,
        )
        .with_status(502)
    }
}

/// Non-negative float to integer without an `as` cast.
fn whole(x: f64) -> Option<u64> {
    (x.is_finite() && x >= 0.0)
        .then(|| format!("{:.0}", x.floor()).parse().ok())
        .flatten()
}

fn parse_output(v: &Value) -> Option<Resolved> {
    let f = v
        .get("requested_formats")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .unwrap_or(v);
    let acodec = f.get("acodec").and_then(Value::as_str).unwrap_or("");
    let ext = f.get("ext").and_then(Value::as_str).unwrap_or("");
    let (container, codec, mime) = if acodec.contains("opus") {
        ("webm", "opus", "audio/webm")
    } else if acodec.starts_with("mp4a") || ext == "m4a" {
        ("mp4", "aac", "audio/mp4")
    } else {
        return None;
    };
    let num = |k: &str| {
        f.get(k)
            .and_then(|x| x.as_u64().or_else(|| x.as_f64().and_then(whole)))
    };
    let itag = f.get("format_id")?.as_str()?.parse().ok()?;
    let headers = f
        .get("http_headers")
        .and_then(Value::as_object)
        .map_or_default(|h| {
            h.iter()
                .filter(|(k, _)| matches!(k.as_str(), "User-Agent" | "Referer" | "Origin"))
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        });
    Some(Resolved {
        format: Format {
            itag,
            url: Some(f.get("url")?.as_str()?.to_owned()),
            container,
            codec,
            mime,
            bitrate_kbps: num("abr").map_or(0, |a| u32::try_from(a).unwrap_or(0)),
            size: num("filesize"),
            duration_ms: v
                .get("duration")
                .and_then(Value::as_f64)
                .and_then(|d| whole(d * 1000.0)),
            sample_rate: num("asr").and_then(|s| u32::try_from(s).ok()),
            channels: num("audio_channels").and_then(|c| u8::try_from(c).ok()),
        },
        headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PROXY: &str = "socks5://user:hunter2@127.0.0.1:1080";

    fn ytdlp() -> YtDlp {
        YtDlp {
            bin: PathBuf::from("yt-dlp"),
            proxy: Some(PROXY.into()),
            po_token: Some("tok".into()),
            watch_base: "https://music.invalid/watch?v=".into(),
            timeout: Duration::from_secs(1),
        }
    }

    #[test]
    fn proxy_rides_the_environment_and_stays_off_argv() {
        let y = ytdlp();
        let cmd = y.command("-AAAAAAAAAA", None);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|a| a == "--proxy" || a.contains("hunter2")));
        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().to_ascii_uppercase(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for var in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
            assert!(
                envs.contains(&(var.to_owned(), Some(PROXY.to_owned()))),
                "{var}"
            );
        }
        assert!(envs.contains(&("NO_PROXY".to_owned(), None)));
        let dbg = format!("{y:?}");
        assert!(!dbg.contains("hunter2") && !dbg.contains("tok\""));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn po_token_rides_stdin_and_argv_ends_options() {
        let y = ytdlp();
        let a = y.args("-AAAAAAAAAA", Some("140"));
        let pos = |s: &str| a.iter().position(|x| x == s);
        assert!(!a.iter().any(|x| x.contains("tok")), "{a:?}");
        assert!(pos("--config-locations").is_some_and(|i| a.get(i + 1).is_some_and(|v| v == "-")));
        assert_eq!(
            y.stdin_config().as_deref(),
            Some("--extractor-args \"youtube:po_token=web_music.gvs+tok\"\n")
        );
        let plain = YtDlp {
            po_token: None,
            ..ytdlp()
        };
        assert!(
            !plain
                .args("vid", None)
                .contains(&"--config-locations".to_owned())
        );
        assert_eq!(plain.stdin_config(), None);
        assert!(a.contains(&"140".to_owned()));
        assert_eq!(
            a.last().map(String::as_str),
            Some("https://music.invalid/watch?v=-AAAAAAAAAA")
        );
        assert!(pos("--") < Some(a.len() - 1));
    }

    #[test]
    fn pins_reach_the_selector_only_as_itags() {
        let y = ytdlp();
        let selector = |pin: Option<&str>| {
            let a = y.args("vid", pin);
            a.iter()
                .position(|x| x == "-f")
                .and_then(|i| a.get(i + 1))
                .cloned()
        };
        assert_eq!(selector(Some("opus_webm_160")).as_deref(), Some("251"));
        assert_eq!(selector(Some("aac_m4a_128")).as_deref(), Some("140"));
        assert_eq!(selector(Some("140")).as_deref(), Some("140"));
        for bad in [
            "bestvideo+bestaudio",
            "251/best",
            "opus_webm_999",
            "",
            "12345",
            "--exec=x",
        ] {
            assert_eq!(
                selector(Some(bad)).as_deref(),
                Some(DEFAULT_SELECTOR),
                "{bad}"
            );
        }
        assert_eq!(selector(None).as_deref(), Some(DEFAULT_SELECTOR));
    }

    #[test]
    fn drains_keep_a_bounded_prefix_and_consume_the_rest() {
        let mut src = std::io::Cursor::new(vec![7_u8; 10_000]);
        let kept = drain_bounded(&mut src, 4096);
        assert_eq!(kept.len(), 4096);
        assert_eq!(src.position(), 10_000);
        assert_eq!(
            drain_bounded(std::io::Cursor::new(b"ok".to_vec()), 4096),
            b"ok"
        );
    }

    #[test]
    fn stderr_and_output_parsing() {
        assert_eq!(
            classify_stderr("ERROR: Video unavailable").code,
            "unavailable.removed"
        );
        assert_eq!(
            classify_stderr(
                "ERROR: The uploader has not made this video available in your country"
            )
            .code,
            "unavailable.geo"
        );
        assert_eq!(classify_stderr("Sign in to confirm your age").status, 401);
        assert_eq!(
            classify_stderr("ERROR: This video is age-restricted").status,
            401
        );
        assert_eq!(
            classify_stderr("ERROR: This video may be inappropriate for some users").status,
            401
        );
        for benign in [
            "ERROR: webpage download failed",
            "ERROR: could not parse message",
            "ERROR: image fetch timed out",
            "ERROR: storage error",
            "ERROR: usage error",
        ] {
            assert_eq!(classify_stderr(benign).status, 502, "{benign}");
        }
        let out = json!({ "duration": 200.5, "format_id": "251", "acodec": "opus", "ext": "webm",
            "url": "https://media.invalid/x", "abr": 160.2, "filesize": 4000, "asr": 48000,
            "audio_channels": 2, "http_headers": { "User-Agent": "UA", "Cookie": "x" } });
        let r = parse_output(&out);
        assert_eq!(
            r.as_ref().map(|r| r.format.format_id()),
            Some("opus_webm_160".into())
        );
        assert_eq!(r.as_ref().map(|r| r.headers.len()), Some(1));
    }

    #[test]
    fn network_paths_are_not_a_ytdlp_binary() {
        for bad in [
            r"\\server\share\yt-dlp.exe",
            r"\\?\UNC\server\share\yt-dlp.exe",
            r"\\?\C:\tools\yt-dlp.exe",
            r"\\.\pipe\x",
            r"\??\UNC\server\share\yt-dlp.exe",
            "//server/share/yt-dlp",
            r"/\server\share\yt-dlp",
            "  \\\\server\\share\\yt-dlp.exe",
            "",
            "   ",
        ] {
            assert_eq!(local_bin(bad), None, "{bad:?}");
        }
        for good in [
            r"C:\tools\yt-dlp.exe",
            "/usr/local/bin/yt-dlp",
            "yt-dlp",
            "./yt-dlp",
        ] {
            assert_eq!(local_bin(good), Some(PathBuf::from(good)), "{good:?}");
        }
    }
}
