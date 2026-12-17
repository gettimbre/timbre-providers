# Provider setup checklist

Each provider is a separate binary that `timbre` launches from
`[providers.plugins.<id>]` in `timbre.toml`. Every credential below is your
own: nothing ships in this repository, and nothing here should be committed.

1. Build and print the config blocks:
   `pwsh -File scripts/print-toml.ps1 -Build`
2. Paste the blocks you want into `timbre.toml`, fill the `<...>`
   placeholders (optional keys come commented out), restart `timbre`.
3. Open Sources in the client, pick the provider and press Link (or just
   browse if the provider works without an account).

With the server's setup wizard the same settings can be entered in Sources
instead of `timbre.toml`: every plugin announces its fields and link flows in
`HELLO`, and the env lines below stay as a fallback.

Common options for every block: `proxy_url = "socks5://..."` (becomes
`TIMBRE_PROXY_URL`), `requires_account = true|false` to override what the
plugin announces.

## apple

- Works without an account: catalog search (with `ISRC`), album and artist
  pages, public storefront charts, high-resolution artwork and TTML lyrics.
- `TIMBRE_APPLE_DEV_TOKEN` is optional; without it the plugin discovers the
  public web developer JWT from `music.apple.com` automatically.
- Optional: `TIMBRE_APPLE_STOREFRONT` (two-letter storefront code such as `us`
  or `kz`; defaults to the linked account storefront or `us`) and
  `TIMBRE_APPLE_LANG` (BCP-47 tag such as `en-US` or `ru-RU`).
- Link (optional): sign in at `https://music.apple.com` or paste the
  `media-user-token` cookie (or full `Cookie` header) to browse your Apple Music
  library songs, saved albums, library artists and playlists.
- Zero DRM bypass: `provider-apple` never decrypts FairPlay streams and returns
  `unavailable.drm` on `locate`; Timbre's Smart Source Resolver matches each
  track by `ISRC` and metadata to play it from Local, TIDAL, Qobuz, Yandex,
  SoundCloud or YTM.

## soundcloud

- Works without an account: search, artist and album pages, free streams.
- `TIMBRE_SC_CLIENT_ID` is optional; without it the plugin discovers the
  public web client id itself. Set it only if discovery breaks.
- Link: paste the `oauth_token` from your logged-in soundcloud.com session.
  Opens likes, followings and Go+ full tracks.

## yandex

- Link: open
  https://oauth.yandex.ru/authorize?response_type=token&client_id=23cabbbdc6cd418abb4b39c32c41195d
  and paste the address you land on (or just its `access_token`). Opens My Wave, likes, own,
  liked and generated playlists (Плейлист дня, Дежавю, Премьера, Тайник).
- `TIMBRE_YM_SIGN_KEY`: the `get-file-info` signing key. Without it the
  catalog works and playback / lyrics answer `config_missing`.
- Optional: `TIMBRE_YM_QUALITY` (`lossless` | `hq` | `nq`),
  `TIMBRE_YM_CLIENT` if the signing key belongs to another client header.

## spotify

- Nothing to configure: sign in from the Sources wizard. OAuth uses
  librespot's own client id with `http://127.0.0.1:<port>/login`; pasting the
  whole `/login?code=...` URL also works.
- Account and Premium required. Accounts linked with a Developer Dashboard
  client id need one relink. Spotify refuses audio keys to many newer
  accounts (librespot #1649); those tracks answer `track_unavailable`.
- Optional `TIMBRE_SPOTIFY_CLIENT_ID` + `TIMBRE_SPOTIFY_CLIENT_SECRET` from a
  Developer Dashboard app: search and catalog pages then use an app token
  and avoid the shared librespot rate limit. No second sign-in.

## ytm

- Works without an account. Link: paste the `Cookie` request header of a
  logged-in `music.youtube.com` tab (it must contain `SAPISID`).
- Playback falls back to `yt-dlp`: put it on `PATH` or set
  `TIMBRE_YTDLP_BIN` (a local path) in the plugin's section of the server
  config; `TIMBRE_YTM_YTDLP=off` disables it.
- Optional when YouTube demands it: `TIMBRE_YTM_PO_TOKEN`,
  `TIMBRE_YTM_VISITOR_DATA`.

## qobuz

- `TIMBRE_QOBUZ_APP_ID` (needed for every call) and
  `TIMBRE_QOBUZ_APP_SECRET` (needed only for playback; without it the
  catalog works and playback answers `config_missing`).
- Link: paste the `user_auth_token` of your Qobuz session.
- Hi-Res needs a subscription that allows it; otherwise the best allowed
  format is served.

## tidal

- `TIMBRE_TIDAL_CLIENT_ID` (plus `TIMBRE_TIDAL_CLIENT_SECRET` if your client
  has one). Without it every op answers `config_missing`.
- Link is a device flow: the client shows a code and a link, confirm it on
  the TIDAL page, then press Complete. Tokens refresh on their own.
- Optional: `TIMBRE_TIDAL_COUNTRY` when the session has no country.
- Encrypted streams answer `unavailable.drm`.

## bandcamp

- Works without an account: search, album and artist pages, public MP3-128.
- Link (optional): paste the `identity` cookie of your bandcamp.com session.
  Opens your purchases, wishlist and followed artists. Downloads are never
  fetched.
