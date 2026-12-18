# provider-ytm

YouTube Music through InnerTube `WEB_REMIX`, browser cookies for the
library, optional `yt-dlp` fallback for audio.

- Auth: BYOC browser cookies, signed per request with `SAPISIDHASH` over
  `TIMBRE_YTM_ORIGIN`. Cookies go only to the auth origin
  (`auth_origin` in `client.rs`, `config.auth_origin` otherwise). The cache
  key includes a cookie fingerprint, so a re-link starts a new entry.
- Audio: `ANDROID_VR` `/player`, WebM Opus (itag 251) first, M4A AAC (140)
  fallback. Stream URLs are bound to the egress IP that resolved them, so
  under `TIMBRE_PROXY_URL` or `TIMBRE_YTM_DELIVERY=proxied` the plugin serves
  `proxied` bytes itself; otherwise `http` pinned by itag (`variant`).
- Plain stream URLs in a `/player` answer depend on the visitor id, an
  upstream experiment. An answer without them is asked again as a new visitor,
  three in all (`player.rs`); one that got them is kept in memory until it
  stops. `TIMBRE_YTM_VISITOR_DATA` pins the visitor and turns this off.
- yt-dlp: found via `TIMBRE_YTDLP_BIN` (local paths only, not a setup
  field) or `PATH`, off with `TIMBRE_YTM_YTDLP=off`, started through the SDK
  spawner. Only numeric itags reach `-f` (`pinned_itag`); the proxy goes
  through env and the PO token through stdin (`--config-locations -`),
  never argv. A PO token with characters outside base64 is dropped. Output is size-capped and bounded by `TIMBRE_YTDLP_TIMEOUT_SECS`.
- Bot checks and cipher failures have their own codes (`upstream.bot_check`,
  `upstream.cipher`) so the host can tell them from a removed video.
- Lyrics: the lyrics tab browse goes to the `ANDROID_MUSIC` client first,
  anonymously (never with the linked session). It returns cue times only
  for some visitor ids, an upstream experiment; a visitor that got cues is
  kept in memory (`lyrics.rs`), and until one is found each call tries two
  new ones. `TIMBRE_YTM_VISITOR_DATA` overrides that. Lines go out with
  `start_ms` only when every line has a cue; anything else falls back to the
  `WEB_REMIX` description shelf as plain text.
- Mixes and stations: `mixes` browses `FEmusic_home` with the linked session
  (empty without one, never `auth.required`), returning My Supermix as a
  `station` (`st.<id>`) and My Mix / Discover / New Release / Archive / Replay
  playlists as `playlist` (`pl.<id>`). `station` starts Supermix when called
  without seed/station, `RDAMVM<videoId>` for a track seed, the artist page's
  radio playlist id for an artist seed, and continues via `next` continuation
  tokens in `session`. Live `FEmusic_home` and artist radio shapes are
  unverified against a real account in this task.
