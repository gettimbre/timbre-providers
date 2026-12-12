# provider-spotify

Web API catalog and library, librespot for audio (Premium required).

- Auth: OAuth PKCE (S256) under librespot's desktop client id, read from
  `librespot-core` at runtime. A Developer Dashboard client id cannot play
  audio (login5 and spclient reject it), so do not "fix" this to BYOC.
  Refresh goes back through `CredentialsUpdated`; refresh locks are per
  account (`token.rs`).
- Optional `TIMBRE_SPOTIFY_CLIENT_ID` / `_SECRET` give search and fetch their
  own `client_credentials` token; the shared librespot id is often rate
  limited on the Web API. Development Mode limits apply: search `limit <= 10`,
  batch `?ids=` falls back to single GETs once refused.
- Delivery: `proxied` Ogg Vorbis. The 167-byte Spotify header is sliced off,
  so the logical size is file size - 167 and every `read` offset is shifted.
- librespot: sessions per account, login outside the map lock, every
  `block_on` under a 20 s timeout answering a retryable 504
  (`upstream.timeout`). The ranged HTTP source uses the media agent.
- deny.toml exceptions (old rustls, quick-xml, rsa) all come from librespot
  0.8; revisit them when bumping it.
