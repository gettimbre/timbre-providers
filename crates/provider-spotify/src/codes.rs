//! Plugin error codes. The server reads `not_found`, `auth.pending`,
//! `auth.slow_down` and `unavailable.*` by exact spelling.

pub(crate) const AUTH_DENIED: &str = "auth.denied";
pub(crate) const AUTH_FORBIDDEN: &str = "auth.forbidden";
pub(crate) const AUTH_REQUIRED: &str = "auth.required";
pub(crate) const AUTH_UNAUTHORIZED: &str = "auth.unauthorized";
pub(crate) const FORMAT_MISMATCH: &str = "format.mismatch";
pub(crate) const LINK_STATE_UNKNOWN: &str = "link.state_unknown";
pub(crate) const UNAVAILABLE_DRM: &str = "unavailable.drm";
pub(crate) const UNAVAILABLE_GEO: &str = "unavailable.geo";
pub(crate) const UNAVAILABLE_KEY: &str = "unavailable.key";
pub(crate) const UNAVAILABLE_PREVIEW_ONLY: &str = "unavailable.preview_only";
pub(crate) const UNAVAILABLE_REMOVED: &str = "unavailable.removed";
pub(crate) const UPSTREAM_AUDIO_IO: &str = "upstream.audio_io";
pub(crate) const UPSTREAM_BAD_CONTAINER: &str = "upstream.bad_container";
pub(crate) const UPSTREAM_BODY: &str = "upstream.body";
pub(crate) const UPSTREAM_CATALOG_AUTH: &str = "upstream.catalog_auth";
pub(crate) const UPSTREAM_DECODE: &str = "upstream.decode";
pub(crate) const UPSTREAM_HTTP: &str = "upstream.http";
pub(crate) const UPSTREAM_LIBRESPOT: &str = "upstream.librespot";
pub(crate) const UPSTREAM_NO_REFRESH_TOKEN: &str = "upstream.no_refresh_token";
pub(crate) const UPSTREAM_RATE_LIMITED: &str = "upstream.rate_limited";
pub(crate) const UPSTREAM_SHORT_BODY: &str = "upstream.short_body";
pub(crate) const UPSTREAM_SIZE_UNKNOWN: &str = "upstream.size_unknown";
pub(crate) const UPSTREAM_TIMEOUT: &str = "upstream.timeout";
pub(crate) const UPSTREAM_TRANSPORT: &str = "upstream.transport";

/// 502 with a fixed message; the upstream detail goes to stderr only.
pub(crate) fn upstream(
    code: &str,
    public: &str,
    detail: impl std::fmt::Display,
    retryable: bool,
) -> timbre_provider_sdk::PluginError {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{public}: {detail}");
    timbre_provider_sdk::PluginError::new(code, public.to_owned(), retryable).with_status(502)
}
