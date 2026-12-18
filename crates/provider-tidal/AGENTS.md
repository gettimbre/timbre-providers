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
- Mixes and stations: `mixes` reads `/v1/pages/my_collection_my_mixes` (empty
  without an account) and emits `mix.<id>` playlist items readable via
  `collection_items` (`/v1/mixes/{id}/items`). `station` serves
  `/v1/tracks/{id}/radio` and `/v1/artists/{id}/radio` with the offset carried
  in `session`; calling `start` without seed or station seeds from the user's
  first favorite track. Live mixes page and artist radio shapes are unverified
  against a real account in this task.
- Playlist edits are ETag-guarded; a mismatch answers `upstream.conflict`.
