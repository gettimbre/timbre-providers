# provider-apple

Apple Music catalog, personal library, and TTML synced lyrics plugin for
Timbre, with zero DRM bypass.

- Config: all optional. `TIMBRE_APPLE_DEV_TOKEN` supplies a developer JWT;
  when unset, the plugin discovers the public web developer JWT from
  `music.apple.com` and refreshes it once on 401/403 (under a cooldown when a
  user token is sent). `TIMBRE_APPLE_STOREFRONT` pins a 2-letter storefront
  (default: auto-detected from `/v1/me/storefront` when linked, else `us`).
  `TIMBRE_APPLE_LANG` sets the optional `l` language query parameter.
- Auth: `account_optional = true`. Linking an optional `media-user-token`
  cookie (via browser session or paste) unlocks the user's Apple Music
  library songs, saved albums, library artists and personal playlists as
  `scope: "account"` items. Without an account, catalog search, browse,
  charts, album/artist pages and public lyrics still work.
- Playback (zero DRM bypass): `deliveries` is empty and `locate` always
  answers `unavailable.drm` (HTTP 409, non-retryable). Every catalog track
  carries its `ISRC`, title, artists and `duration_ms` so the Timbre server's
  Smart Source Resolver transparently plays the recording from Local, TIDAL,
  Qobuz, Yandex, SoundCloud or YTM.
- Lyrics: fetches `/syllable-lyrics` (falling back to `/lyrics`) and parses
  Apple Music TTML (word/syllable-synced, line-synced, and plain) into
  monotonic `LyricLine` entries without external XML dependencies.
- Origins and secrets: `Authorization` and `Media-User-Token` go only to the
  configured API origin (redirects disabled; off-origin `next` cursors are
  refused with `upstream.foreign_url`). Web JWT asset discovery stays on
  `music.apple.com` / `*.apple.com` over HTTPS. Structs holding tokens redact
  them in `Debug`.
- Mixes and stations: `mixes` reads `/v1/me/recommendations` when linked
  (empty without `Media-User-Token`, never `auth.required`), exposing stations
  as `st.<id>` and recommendation playlists as `playlist` items. `station`
  resolves track/artist seeds through `/v1/catalog/{sf}/{songs,artists}/{id}/station`
  and pages tracks via `POST /v1/me/stations/next-tracks/{id}` with ISRC and
  duration preserved for Smart Source Resolver. `locate` keeps answering
  `unavailable.drm`. Live recommendations and station endpoints are unverified
  against a real account in this task.
- Mock overrides: `TIMBRE_APPLE_API_BASE`, `TIMBRE_APPLE_WEB_BASE` and
  `TIMBRE_APPLE_ART_BASE` are read only with the `mock-endpoints` feature.
