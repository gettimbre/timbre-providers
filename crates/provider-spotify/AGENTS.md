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
- librespot: sessions per account, the least recently used one goes first and
  shuts down with its last open stream. Login outside the map lock, every
  `block_on` under a 20 s timeout answering a retryable 504
  (`upstream.timeout`). The ranged HTTP source uses the media agent.
- Mixes, stations and related: `mixes` scans `/me/playlists` for
  Spotify-owned (`owner.id == "spotify"`) generated playlists (`Daily Mix 1-6`,
  `Discover Weekly`, `Release Radar`) and never searches by name. Rootlist
  protobuf decoding is not implemented because `librespot-protocol` is not a
  direct dependency; if the Web API returns 404 for a playlist's tracks,
  `collection_items` falls back to `librespot_metadata::playlist::Playlist::get`
  (`spclient.get_playlist`). Without an account `mixes` returns an empty list.
  `station` and `related` use `SpClient::get_apollo_station`, `get_next_page`
  and `get_radio_for_track` (all under the 20 s timeout). Calling `station`
  `start` without seed or station seeds from the first liked track (`/me/tracks`).
  Live radio and generated playlist availability are unverified against a real
  account in this task.
- deny.toml exceptions (old rustls, quick-xml, rsa) all come from librespot
  0.8; revisit them when bumping it.
