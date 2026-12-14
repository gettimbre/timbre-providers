//! Test double for `yt-dlp -J`: answers for synthetic ids only, logs its
//! argv and any `--config-locations -` stdin to `FAKE_YTDLP_LOG`, and points
//! media at `FAKE_YTDLP_MEDIA_BASE`.

use std::io::{Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdin = String::new();
    if args.windows(2).any(|w| w == ["--config-locations", "-"]) {
        let _ = std::io::stdin().read_to_string(&mut stdin);
    }
    if let Ok(log) = std::env::var("FAKE_YTDLP_LOG") {
        let _ = std::fs::write(log, format!("{}\n--stdin--\n{stdin}", args.join("\n")));
    }
    let id = args
        .last()
        .and_then(|u| u.rsplit_once("v="))
        .map_or_default(|(_, id)| id.to_owned());
    if id.contains("Gone") {
        let _ = writeln!(
            std::io::stderr(),
            "ERROR: [youtube] {id}: Video unavailable"
        );
        return ExitCode::FAILURE;
    }
    let base = std::env::var("FAKE_YTDLP_MEDIA_BASE").unwrap_or_default();
    let body = serde_json::json!({
        "id": id, "duration": 201.0,
        "format_id": "251", "acodec": "opus", "ext": "webm", "abr": 160.0, "asr": 48000,
        "audio_channels": 2, "filesize": 600_000,
        "url": format!("{base}/videoplayback?id={id}&itag=251&src=ytdlp"),
        "http_headers": { "User-Agent": "fake-ytdlp", "Accept": "*/*" }
    });
    let _ = writeln!(std::io::stdout(), "{body}");
    ExitCode::SUCCESS
}
