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

## Building & Verifying

```sh
cargo build --release --bin provider-soundcloud
cargo test
```

Run protocol conformance against a local mock or live target with
`timbre-plugin-conformance` from `../timbre/plugin-sdk`.
