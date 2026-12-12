# provider-soundcloud

Public SoundCloud catalog without an account; an optional OAuth token opens
`/me`, likes, private playlists and subscriber streams.

- `client_id`: `TIMBRE_SC_CLIENT_ID`, or scraped from the web app's JS
  bundles and refreshed once on 401/403. A request made with a user token does
  not trigger a re-scrape when only the token is at fault
  (`token_rotation_allowed`).
- Origins: `next_href` cursors and `transcoding.url` come from upstream JSON
  and carry the OAuth header and `track_authorization`; `get_url_json`
  refuses anything off the API origin (`upstream.foreign_url`).
- Delivery: HLS first (AAC-LC fMP4, MP3) as `Locator::Hls`, progressive
  `Locator::Http` as fallback. Encrypted HLS is `unavailable.drm`; a 30 s
  snippet is `unavailable.preview_only`.
- `secret_token` and `track_authorization` are redacted in `Debug`
  (`model.rs`); keep that for any new field of the same kind.
