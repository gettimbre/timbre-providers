//! Plugin error codes this provider reports.

pub(crate) const AUTH_REQUIRED: &str = "auth.required";
pub(crate) const AUTH_UNAUTHORIZED: &str = "auth.unauthorized";
pub(crate) const AUTH_FORBIDDEN: &str = "auth.forbidden";
pub(crate) const NOT_FOUND: &str = "not_found";
pub(crate) const UNAVAILABLE_DRM: &str = "unavailable.drm";
pub(crate) const UPSTREAM_HTTP: &str = "upstream.http";
pub(crate) const UPSTREAM_DECODE: &str = "upstream.decode";
pub(crate) const UPSTREAM_TRANSPORT: &str = "upstream.transport";
pub(crate) const UPSTREAM_BODY: &str = "upstream.body";
pub(crate) const UPSTREAM_RATE_LIMITED: &str = "upstream.rate_limited";
pub(crate) const UPSTREAM_FOREIGN_URL: &str = "upstream.foreign_url";
pub(crate) const DEV_TOKEN_UNAVAILABLE: &str = "upstream.dev_token_unavailable";
