# provider-qobuz

Qobuz catalog, library and Hi-Res FLAC, bring-your-own app credentials.

- Config: `TIMBRE_QOBUZ_APP_ID` for every call; `TIMBRE_QOBUZ_APP_SECRET`
  only signs `track/getFileUrl` (MD5 request signature). Without the secret
  the catalog works and playback answers `config_missing`.
- Auth: `user_auth_token` linked through a token prompt, sent as a header to
  the API origin only.
- Delivery: format tiers 27 (FLAC 24/192), 7 (24/96), 6 (16/44.1), 5 (MP3
  320). `http` locators are pinned by `format_id`; `proxied` under
  `TIMBRE_PROXY_URL` / `TIMBRE_QOBUZ_DELIVERY=proxied`.
- Signed file URLs are entitlement-bound: the cache in `stream.rs` is keyed by
  account id, format and track. A sample-only answer is
  `unavailable.preview_only`, not a short stream.
- `library.write` edits favorites and playlists.
