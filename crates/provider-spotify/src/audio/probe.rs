//! One-shot live check, logged to stderr without tokens: which Web API token
//! sources Spotify still serves for this session and whether `/v1/search`
//! answers 429 with each. Runs after the first AP login of the process.

use librespot_core::Session;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::runtime::Handle;

static DONE: AtomicBool = AtomicBool::new(false);
const SCOPES: &str = "user-read-private,user-library-read,playlist-read-private";
const WAIT: Duration = Duration::from_secs(15);

pub(crate) fn run_once(rt: &Handle, session: &Session) {
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let (rt, session) = (rt.clone(), session.clone());
    let own = std::env::var("TIMBRE_SPOTIFY_CLIENT_ID")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    std::thread::spawn(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(WAIT))
            .build()
            .into();
        let token = |fut| -> Result<String, String> {
            match rt.block_on(async { tokio::time::timeout(WAIT, fut).await }) {
                Ok(Ok(t)) => Ok(t),
                Ok(Err(e)) => Err(e),
                Err(_) => Err("timed out".to_owned()),
            }
        };
        let s = &session;
        let login5 = token(Box::pin(async move {
            s.login5()
                .auth_token()
                .await
                .map(|t| t.access_token)
                .map_err(|e| e.to_string())
        }) as Fut<'_>);
        report(&agent, "login5", login5);
        let builtin = s.client_id();
        let km = token(mint(s, builtin));
        report(&agent, "keymaster librespot id", km);
        if let Some(id) = own {
            let km = token(mint(s, id));
            report(&agent, "keymaster TIMBRE_SPOTIFY_CLIENT_ID", km);
        }
    });
}

type Fut<'a> = std::pin::Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

fn mint(session: &Session, client_id: String) -> Fut<'_> {
    Box::pin(async move {
        session
            .token_provider()
            .get_token_with_client_id(SCOPES, &client_id)
            .await
            .map(|t| t.access_token)
            .map_err(|e| e.to_string())
    })
}

fn report(agent: &ureq::Agent, label: &str, token: Result<String, String>) {
    let line = match token {
        Err(e) => format!("probe {label}: no token: {e}"),
        Ok(t) => match agent
            .get("https://api.spotify.com/v1/search")
            .query("q", "fahrradsattel")
            .query("type", "track")
            .query("limit", "1")
            .header("Authorization", &format!("Bearer {t}"))
            .call()
        {
            Ok(r) => {
                let retry = r
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-");
                format!(
                    "probe {label}: token ok, /v1/search HTTP {} retry-after {retry}",
                    r.status().as_u16()
                )
            }
            Err(e) => format!("probe {label}: token ok, /v1/search failed: {e}"),
        },
    };
    let _ = writeln!(std::io::stderr(), "{line}");
}
