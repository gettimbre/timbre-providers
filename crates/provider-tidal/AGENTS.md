# provider-tidal

TIDAL catalog, library, lyrics and lossless / Hi-Res FLAC, bring-your-own
client id.

- Config: `TIMBRE_TIDAL_CLIENT_ID` (missing answers `config_missing`),
  optional `TIMBRE_TIDAL_CLIENT_SECRET`, `TIMBRE_TIDAL_COUNTRY`.
- Auth: OAuth device-code flow (`auth_pending` 409 while the user confirms).
  Refresh runs under a per-account lock and goes back through
  `CredentialsUpdated`; the host's CAS answer decides whether the new
  generation is cached.
- Origins: the bearer goes only to the configured API origin
  (`client.rs`, test `bearer_never_leaves_the_api_origin`).
- Delivery: `playbackinfo` per quality tier. BTS and single-file DASH as
  `http`, or `proxied` under `TIMBRE_PROXY_URL` /
  `TIMBRE_TIDAL_DELIVERY=proxied` (`=http` forces `http`); segmented DASH is
  always `proxied`, concatenating init and media segments (`pump.rs`). Any
  encrypted stream is `unavailable.drm`.
- Playlist edits are ETag-guarded; a mismatch answers `upstream.conflict`.
