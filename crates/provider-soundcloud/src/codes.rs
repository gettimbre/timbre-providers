//! Plugin error codes reported to the host.

pub(crate) const FOREIGN_URL: &str = "upstream.foreign_url";
pub(crate) const AUTH_FAILED: &str = "upstream.auth_failed";
pub(crate) const TRANSPORT: &str = "upstream.transport";
pub(crate) const BODY: &str = "upstream.body";
pub(crate) const SHORT_BODY: &str = "upstream.short_body";
pub(crate) const RATE_LIMITED: &str = "upstream.rate_limited";
pub(crate) const CLIENT_ID_UNAVAILABLE: &str = "upstream.client_id_unavailable";
pub(crate) const ASSET_STATUS: &str = "upstream.asset_status";
pub(crate) const DECODE: &str = "upstream.decode";
pub(crate) const HTTP: &str = "upstream.http";
pub(crate) const UNAUTHORIZED: &str = "auth.unauthorized";
pub(crate) const FORBIDDEN: &str = "auth.forbidden";
pub(crate) const AUTH_REQUIRED: &str = "auth.required";
pub(crate) const BAD_CURSOR: &str = "upstream.bad_cursor";
pub(crate) const CURSOR_LOOP: &str = "upstream.cursor_loop";
pub(crate) const EMPTY_MEDIA_URL: &str = "upstream.empty_media_url";
pub(crate) const UNAVAILABLE_GEO: &str = "unavailable.geo";
pub(crate) const UNAVAILABLE_REMOVED: &str = "unavailable.removed";
pub(crate) const UNAVAILABLE_PREVIEW_ONLY: &str = "unavailable.preview_only";
pub(crate) const UNAVAILABLE_DRM: &str = "unavailable.drm";
pub(crate) const FORMAT_MISMATCH: &str = "format.mismatch";
