# provider-bandcamp

Public catalog (search, album, track, artist pages) scraped from HTML and the
embedded `data-tralbum` JSON, no account needed (`account_optional`).

- Auth: optional `identity` cookie through a token prompt opens the fan
  collection, wishlist and followed artists as `scope: "account"` items. The
  cookie goes only to the Bandcamp origin.
- Delivery: the public `mp3-128` stream as `http`, or `proxied` under
  `TIMBRE_PROXY_URL` / `TIMBRE_BANDCAMP_DELIVERY=proxied`. Stream URLs expire;
  an expired one answers `upstream.url_expired` (410, retryable).
- Purchases carry download availability flags in `ext`, never download links.
- Config: none required. `TIMBRE_BANDCAMP_BASE` and
  `TIMBRE_BANDCAMP_SITE_TEMPLATE` exist for mocks and are read only with
  the `mock-endpoints` feature.
- Page parsing breaks when Bandcamp changes markup: keep a trimmed fixture of
  each page shape in `tests/mock_e2e/fixtures.rs` and update it with the fix.
