//! Plugin error codes this crate returns.

pub(crate) const AUTH_FORBIDDEN: &str = "auth.forbidden";
pub(crate) const AUTH_REQUIRED: &str = "auth.required";
pub(crate) const AUTH_UNAUTHORIZED: &str = "auth.unauthorized";
pub(crate) const FORMAT_MISMATCH: &str = "format.mismatch";
pub(crate) const UNAVAILABLE_GEO: &str = "unavailable.geo";
pub(crate) const UNAVAILABLE_PREVIEW_ONLY: &str = "unavailable.preview_only";
pub(crate) const UNAVAILABLE_REMOVED: &str = "unavailable.removed";
pub(crate) const UPSTREAM_BAD_KEY: &str = "upstream.bad_key";
pub(crate) const UPSTREAM_BODY: &str = "upstream.body";
pub(crate) const UPSTREAM_DECODE: &str = "upstream.decode";
pub(crate) const UPSTREAM_EMPTY_MEDIA_URL: &str = "upstream.empty_media_url";
pub(crate) const UPSTREAM_HTTP: &str = "upstream.http";
pub(crate) const UPSTREAM_MEDIA_EXPIRED: &str = "upstream.media_expired";
pub(crate) const UPSTREAM_RATE_LIMITED: &str = "upstream.rate_limited";
pub(crate) const UPSTREAM_SHORT_BODY: &str = "upstream.short_body";
pub(crate) const UPSTREAM_SIGN_REJECTED: &str = "upstream.sign_rejected";
pub(crate) const UPSTREAM_SIZE_UNKNOWN: &str = "upstream.size_unknown";
pub(crate) const UPSTREAM_TRANSPORT: &str = "upstream.transport";
pub(crate) const UPSTREAM_TRANSPORT_UNSUPPORTED: &str = "upstream.transport_unsupported";
