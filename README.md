# timbre-providers

Music provider plugins for [Timbre](https://github.com/gettimbre/timbre). Each
crate builds one standalone binary that a Timbre server launches as a child
process and talks to over the `timbre-provider-v1` protocol: search, metadata,
the user's library and audio from one streaming service. The server core stays
free of any service-specific code; everything that knows about Apple Music,
SoundCloud, Spotify, Yandex Music, YouTube Music, Qobuz, TIDAL or Bandcamp lives
here.

Rules for changing a plugin are in [AGENTS.md](AGENTS.md) and in each crate's
own AGENTS.md.

## Install

Prebuilt plugins for Windows x64, Linux x86_64 and macOS arm64 are on the
[Releases](https://github.com/gettimbre/timbre-providers/releases) page: one
archive per platform with every plugin in it, and `SHA256SUMS.txt`. The
install scripts take the latest release, check its SHA-256, and put the
binaries in `~/.local/share/timbre/plugins` (Linux, macOS) or
`%LOCALAPPDATA%\timbre\plugins` (Windows):

```sh
curl -fsSL https://raw.githubusercontent.com/gettimbre/timbre-providers/main/install.sh | sh -s -- --print-toml
```

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/gettimbre/timbre-providers/main/install.ps1))) -PrintToml
```

`--print-toml` / `-PrintToml` prints a `[providers.plugins.<id>]` block per
plugin with its absolute path and SHA-256, ready to append to `timbre.toml`.
Without it, the plain `... | sh` and `irm ... | iex` forms only install.
`TIMBRE_PROVIDERS_VERSION` picks a release, `TIMBRE_PLUGINS_DIR` another
directory. Settings and accounts each plugin needs are in
[SETUP_PROVIDERS.md](SETUP_PROVIDERS.md).

## Updating

A Timbre server from 0.1.4 on updates the plugins its `timbre.toml` names:

```sh
timbre providers update --check   # list the plugins that differ from the latest release
timbre providers update           # swap them in and rewrite their sha256 pins
```

It downloads this repository's latest release for its platform, checks the
archive against `SHA256SUMS.txt` before unpacking it, replaces each
configured `provider-<id>` binary whose file name the archive holds (the old
one stays as `<name>.old` until the next start) and changes only the `sha256`
values of those plugins in `timbre.toml`. Plugins the release does not ship
are left alone; new ones are listed, not installed. Restart the server
afterwards.

The command relies on the release layout the release workflow produces:
`timbre-providers-v<version>-<target>.zip` (Windows) or `.tar.gz` (Linux,
macOS) holding `LICENSE`, `README.md` and one `provider-<id>` binary per
plugin at the archive root, and a `SHA256SUMS.txt` written by `sha256sum`
with one `<sha256>  <archive name>` line per archive.

## Included Providers

- `provider-apple` (`crates/provider-apple`):
  - Public Apple Music Web API (`amp-api.music.apple.com`) catalog search
    (songs with `ISRC`, albums, artists, playlists), batch `fetch`, multi-page
    album tracklists, artist pages (bio, top tracks, discography, similar),
    related tracks, public storefront charts and high-resolution `mzstatic.com`
    artwork without requiring an account (`account_optional`).
  - Automatic discovery and rotation of the public web developer JWT from
    `music.apple.com`, or an explicit `TIMBRE_APPLE_DEV_TOKEN`; storefront
    selection via `TIMBRE_APPLE_STOREFRONT`, automatic `/v1/me/storefront`
    detection when linked, or default `us`. Optional `TIMBRE_APPLE_LANG`.
  - Optional `media-user-token` cookie linking (browser session or paste) for
    personal library songs, saved albums, library artists and user playlists as
    `scope: "account"` items (promoting catalog-backed entries to their catalog
    ids with `ISRC`).
  - Apple Music TTML lyrics (`/syllable-lyrics` with `/lyrics` fallback):
    parses word/syllable-synced, line-synced and plain TTML into monotonic
    synced lines.
  - Zero DRM bypass: advertises empty `deliveries` and honestly answers
    `unavailable.drm` (HTTP 409) on `locate` so Timbre's Smart Source Resolver
    transparently plays every Apple Music track from Local, TIDAL, Qobuz,
    Yandex, SoundCloud or YTM using `ISRC` and track metadata.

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
  - OAuth 2.0 PKCE (S256) under librespot's own desktop client id, read from
    `librespot-core` at runtime: no Spotify app to register. login5 and
    spclient reject AP credentials from a Developer Dashboard app, so a BYOC
    client id cannot play audio. Redirect `http://127.0.0.1:<port>/login`.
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
  - Configuration: none required. Optional `TIMBRE_SPOTIFY_CLIENT_ID` plus
    `TIMBRE_SPOTIFY_CLIENT_SECRET` (a Dashboard app) switch search, fetch and
    album/artist pages to a `client_credentials` app token with its own rate
    limit; the shared librespot client id is usually rate limited on the Web
    API. Without them, track `fetch` falls back to librespot metadata on 429
    or 5xx, and `locate` skips the Web API playability check. Optional
    `TIMBRE_PROXY_URL` and `TIMBRE_SPOTIFY_OAUTH_CLIENT_ID`.
    `TIMBRE_SPOTIFY_REDIRECT_URI` is ignored.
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
    (`encraw`/`raw`), `TIMBRE_YM_CLIENT`.

- `provider-ytm` (`crates/provider-ytm`):
  - InnerTube `WEB_REMIX` search (songs, albums, artists, playlists with
    continuation paging), `fetch` via `next` / `browse`, album and artist pages,
    largest `lh3` / `yt3` / `i.ytimg.com` artwork.
  - BYOC browser cookies (`Cookie` header, signed with `SAPISIDHASH`) for Liked
    Music, saved playlists, albums and artists; personal lists use
    `scope: "account"`; signed-out cookies surface as 401.
  - Audio from `ANDROID_VR` `/player`: WebM Opus (itag 251) first, M4A AAC
    (itag 140) fallback, `http` locators pinned by itag (`variant`), or
    `proxied` reads when `TIMBRE_PROXY_URL` / `TIMBRE_YTM_DELIVERY=proxied`
    binds stream URLs to the plugin's egress.
  - Optional `yt-dlp` fallback (`TIMBRE_YTDLP_BIN` or `PATH`, disabled with
    `TIMBRE_YTM_YTDLP=off`) started via the SDK spawner, passing
    `TIMBRE_PROXY_URL` through env and `TIMBRE_YTM_PO_TOKEN` through stdin.
    `TIMBRE_YTDLP_BIN` is a server config setting only, never offered in the
    setup wizard, and must be a local path.
  - Closed `unavailable.{geo,removed,preview_only}` / 401 mapping for
    region-locked, removed, Premium-only, age- and sign-in-gated videos.

- `provider-qobuz` (`crates/provider-qobuz`):
  - BYOC only: `TIMBRE_QOBUZ_APP_ID` for every call, `TIMBRE_QOBUZ_APP_SECRET`
    only for signed `track/getFileUrl` (without it the catalog still works and
    playback answers `config_missing`); `user_auth_token` is linked
    through a token prompt.
  - Search by `kinds`, fetch, album (discs, label, UPC, release type, best
    bit depth and sample rate), artist (biography, top tracks, discography,
    similar), typed collections over favorites and playlists, and
    `library.write` for favorites and playlist edits.
  - FLAC 24/192 (27), 24/96 (7), 16/44.1 (6) and MP3 320 (5) as `http`
    locators pinned by `format_id`, or `proxied` reads under
    `TIMBRE_PROXY_URL` / `TIMBRE_QOBUZ_DELIVERY=proxied`.

- `provider-tidal` (`crates/provider-tidal`):
  - BYOC device-flow OAuth (`TIMBRE_TIDAL_CLIENT_ID`, optional
    `TIMBRE_TIDAL_CLIENT_SECRET`) with transparent refresh through the
    `CredentialsUpdated` CAS; no client id answers `config_missing`.
  - Search by `kinds`, fetch, album (discs, label, UPC, release type), artist
    (bio, top tracks, discography, similar), related, lyrics (synced LRC and
    plain), typed collections and `library.write` for favorites and playlists;
    loudness, BPM, musical key, ISRC and explicit flags.
  - `playbackinfo` BTS and single-file DASH as `http` locators (`proxied`
    under `TIMBRE_PROXY_URL` / `TIMBRE_TIDAL_DELIVERY=proxied`), segmented
    DASH always through `proxied` reads, `unavailable.drm` for any encrypted
    stream.
- `provider-bandcamp` (`crates/provider-bandcamp`):
  - Public search, album, track and artist pages without an account
    (`account_optional`), public MP3-128 streams as `http` or `proxied`.
  - An optional `identity` cookie (token prompt) opens the purchased
    collection, wishlist and followed artists as `account` items; purchases
    carry download availability flags in `ext`, never download links.

## Build

Needs the Rust toolchain from `rust-toolchain.toml` (rustup installs it) and
[just](https://github.com/casey/just). The SDK comes from the public Timbre
repo at the rev pinned in `Cargo.toml`, so a plain clone builds:

```sh
cargo build --release --locked -p provider-qobuz      # one plugin
cargo build --release --locked --workspace            # all of them
```

Binaries land in `target/release/provider-<id>[.exe]`.

A `vX.Y.Z` tag equal to the workspace version in `Cargo.toml` runs
`.github/workflows/release.yml`, which builds the release archives and
`SHA256SUMS.txt`; running that workflow by hand is a dry run that keeps them
as workflow artifacts.

## Checks

```sh
just setup   # once: installs the pinned cargo-deny
just ci      # fmt, clippy -D warnings, cargo deny, tests
```

`just ci` first installs `timbre-plugin-conformance` from the pinned SDK rev
into `target/conformance`; every crate's mock e2e suite runs it against the
plugin. To use another build of the tool, set `TIMBRE_CONFORMANCE_BIN`.
`.github/workflows/ci.yml` runs the same gate.

## Bumping the SDK

The SDK and `timbre-plugin-conformance` both come from the `rev` in the root
`Cargo.toml`. To move it, in a commit of its own:

```sh
# edit rev = "..." in Cargo.toml to the new gettimbre/timbre commit
cargo update -p timbre-provider-sdk
just ci
```

`just ci` reinstalls the conformance tool from the new rev, so a protocol
change fails there first.

## Local SDK

To build against a Timbre checkout next to this repo (`../timbre`) instead of
the pinned rev, create `.cargo/config.toml` (ignored by git):

```toml
[patch."https://github.com/gettimbre/timbre.git"]
timbre-provider-sdk = { path = "../timbre/plugin-sdk" }
```

The patch rewrites the SDK entry in `Cargo.lock`, so `--locked` and `just ci`
refuse to run while it is in place; use plain `cargo test`, and point
`TIMBRE_CONFORMANCE_BIN` at `../timbre/plugin-sdk/target/debug/timbre-plugin-conformance`
if the protocol changed. Do not commit `Cargo.lock` while patched. When the
SDK change is on Timbre's `main`, move the `rev` in `Cargo.toml`, delete the
patch and run `just ci`.

## Adding a plugin to a Timbre server

Timbre runs a plugin only if its SHA-256 matches the pin in the server
config, so every rebuild needs a new pin. Build, hash, then add a block to
`timbre.toml`:

```sh
cargo build --release --locked -p provider-qobuz
sha256sum target/release/provider-qobuz        # Linux
shasum -a 256 target/release/provider-qobuz    # macOS
(Get-FileHash target/release/provider-qobuz.exe).Hash.ToLower()   # PowerShell
```

```toml
[providers.plugins.qobuz]
binary = "/opt/timbre/plugins/provider-qobuz"
sha256 = "<64 hex chars from above>"

[providers.plugins.qobuz.env]
TIMBRE_QOBUZ_APP_ID = "<app id>"
TIMBRE_QOBUZ_APP_SECRET = "<app secret>"
```

On Windows, `pwsh -File scripts/print-toml.ps1 -Build` builds the plugins and
prints these blocks with real paths and hashes and placeholder settings. Fill
credentials in `timbre.toml` only; never commit it or a filled-in
`plugins.toml`. What each provider needs is in
[SETUP_PROVIDERS.md](SETUP_PROVIDERS.md); with the server's setup wizard the
same settings can be entered in the client instead.

## License

[MIT](LICENSE). The pinned `timbre-provider-sdk` is MIT as well; the Timbre
server itself stays AGPL-3.0-only.
