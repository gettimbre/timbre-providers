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
- Delivery: AAC-LC fMP4 HLS (160/96 kbps) is preferred first, then single-file
  progressive MP3 (`Locator::Http`), then HLS MP3 as fallback. HLS streams are
  served via plugin `timed` (`Capability::Timed`) with full per-segment
  buffering, completeness and container-framing verification, per-segment
  backoff retries, and mid-stream manifest refresh on expired CDN URLs.
  Encrypted HLS is `unavailable.drm`; a 30 s snippet is
  `unavailable.preview_only`.
- Mixes and stations: `mixes` reads `/mixed-selections` when linked (empty
  without an OAuth token) and encodes system playlist URNs
  `soundcloud:system-playlists:{slug}:{id}` as `st.{slug}.{id}`, with every
  `:` as `.`. `station` reads `/system-playlists/{urn}`, and
  `/playlists/{urn}` when that answers 404, for
  listed stations, `track-stations`, and `artist-stations`, and continues from
  `/tracks/{last}/related` once the station playlist ends. Live
  `/mixed-selections` and system playlist shapes are unverified against a real
  account in this task.
- `secret_token` and `track_authorization` are redacted in `Debug`
  (`model.rs`); keep that for any new field of the same kind.
