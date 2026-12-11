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
cargo build --release --bin provider-soundcloud --bin provider-yandex
cargo test
```

Run protocol conformance against a local mock or live target with
`timbre-plugin-conformance` from `../timbre/plugin-sdk`.
