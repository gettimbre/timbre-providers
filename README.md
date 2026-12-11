# timbre-providers

External out-of-process `timbre-provider-v1` plugins maintained independently
from the Timbre server core.

## Included Providers

- `provider-soundcloud` (`crates/provider-soundcloud`):
  - Public catalog search, track/playlist fetch, playlist stub hydration, and
    artwork resolution (`-t500x500.jpg`) without requiring a linked account.
  - Optional BYOC OAuth token linking (`TokenPrompt`) for `/me`, liked tracks,
    private playlists, and subscriber streams.
  - HLS-first delivery (`Locator::Hls` AAC-LC fMP4 and MP3) with progressive
    `Locator::Http` fallback, explicit `unavailable.*` classification for
    truncated previews / geo-blocks / encrypted HLS, and shared `TIMBRE_PROXY_URL`
    egress support.

- `provider-spotify` (`crates/provider-spotify`):
  - BYOC OAuth 2.0 PKCE (S256) with your own Spotify app: no bundled client id.
    Refresh is transparent and published as `CREDENTIALS_UPDATED`; the host CAS
    answer decides whether the new generation is cached.
  - Development Mode (February 2026) aware: search `limit <= 10`, batch
    `?ids=` lookups fall back to single GETs once refused, playlist contents via
    `/playlists/{id}/items`.
  - Full metadata: ISRC/UPC, all artist credits, album ref, track/disc number,
    release date and year, genres, copyrights, largest `i.scdn.co` cover,
    `is_playable`/`restrictions`, codec and bitrate.
  - Library: Liked Songs, `me/playlists`, saved albums and followed artists in
    one honestly paged list; personal lists and their contents use
    `scope: "account"`.
  - Audio through `librespot` (Ogg Vorbis up to 320 kbps, Premium required),
    exposed as `proxied` with the 167-byte Spotify header sliced off and
    256 KiB chunked random access. No YouTube or other cross-provider fallback.
  - Configuration: `TIMBRE_SPOTIFY_CLIENT_ID`, `TIMBRE_SPOTIFY_REDIRECT_URI`,
    optional `TIMBRE_PROXY_URL`; `TIMBRE_SPOTIFY_API_BASE`,
    `TIMBRE_SPOTIFY_ACCOUNTS_BASE` and `TIMBRE_SPOTIFY_AUDIO_BASE` exist for
    mocks.
- `provider-yandex` (`crates/provider-yandex`):
  - Search (tracks, albums, artists), batch `fetch` via `POST /tracks`, and
    `avatars.yandex.net` covers at `1000x1000`.
  - BYOC OAuth token linking (`TokenPrompt`, validated via `/account/status`)
    for «Мне нравится», user playlists, and order-preserving stub hydration.
  - Signed `/get-file-info` (HMAC-SHA256). `encraw` FLAC/AAC is served as a
    `proxied` locator and decrypted inside the plugin on `read` with AES-128-CTR
    seeked to the exact byte offset; `raw` MP3 falls back to `Locator::Http`.
  - Closed `unavailable.{geo,removed,preview_only}` mapping, `429 Retry-After`
    backoff, and `TIMBRE_PROXY_URL` egress for CIS-only catalog regions.
  - Configuration: `TIMBRE_YM_SIGN_KEY` (required for playback, never bundled),
    optional `TIMBRE_YM_QUALITY` (`lossless`/`hq`/`nq`), `TIMBRE_YM_TRANSPORT`
    (`encraw`/`raw`), `TIMBRE_YM_CLIENT`, `TIMBRE_YM_API_BASE`, `TIMBRE_YM_ART_BASE`.

## Building & Verifying

```sh
cargo build --release --bin provider-soundcloud --bin provider-spotify --bin provider-yandex
cargo test
```

Run protocol conformance against a local mock or live target with
`timbre-plugin-conformance` from `../timbre/plugin-sdk`.
