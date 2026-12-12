//! Plugin error codes this provider returns.

// Closed set the server reads.
pub(crate) const NOT_FOUND: &str = "not_found";
pub(crate) const UNAVAILABLE_GEO: &str = "unavailable.geo";
pub(crate) const UNAVAILABLE_PREVIEW_ONLY: &str = "unavailable.preview_only";
pub(crate) const UNAVAILABLE_REMOVED: &str = "unavailable.removed";

pub(crate) const AUTH_REQUIRED: &str = "auth.required";
pub(crate) const AUTH_UNAUTHORIZED: &str = "auth.unauthorized";
pub(crate) const CONFIG_AUTH_ORIGIN: &str = "config.auth_origin";
pub(crate) const FORMAT_MISMATCH: &str = "format.mismatch";

pub(crate) const UPSTREAM_BODY: &str = "upstream.body";
pub(crate) const UPSTREAM_BOT_CHECK: &str = "upstream.bot_check";
pub(crate) const UPSTREAM_CIPHER: &str = "upstream.cipher";
pub(crate) const UPSTREAM_CURSOR_LOOP: &str = "upstream.cursor_loop";
pub(crate) const UPSTREAM_DECODE: &str = "upstream.decode";
pub(crate) const UPSTREAM_FORBIDDEN: &str = "upstream.forbidden";
pub(crate) const UPSTREAM_HTTP: &str = "upstream.http";
pub(crate) const UPSTREAM_MEDIA: &str = "upstream.media";
pub(crate) const UPSTREAM_RATE_LIMITED: &str = "upstream.rate_limited";
pub(crate) const UPSTREAM_SHORT_BODY: &str = "upstream.short_body";
pub(crate) const UPSTREAM_SIZE_UNKNOWN: &str = "upstream.size_unknown";
pub(crate) const UPSTREAM_TRANSPORT: &str = "upstream.transport";
pub(crate) const UPSTREAM_URL_EXPIRED: &str = "upstream.url_expired";
pub(crate) const UPSTREAM_YTDLP: &str = "upstream.ytdlp";
pub(crate) const UPSTREAM_YTDLP_TIMEOUT: &str = "upstream.ytdlp_timeout";
