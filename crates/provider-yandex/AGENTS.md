# provider-yandex

Yandex Music catalog, library and lossless playback.

- Config: `TIMBRE_YM_SIGN_KEY` signs `/get-file-info` (HMAC-SHA256) and is
  required for playback; it is never bundled or committed. Optional
  `TIMBRE_YM_QUALITY` (`lossless`/`hq`/`nq`), `TIMBRE_YM_TRANSPORT`
  (`encraw`/`raw`), `TIMBRE_YM_CLIENT`.
- Auth: OAuth token through a token prompt, validated with
  `/account/status`. The desktop OAuth client id in `setup.rs` is the public
  one the official app uses; it is intended and overridable.
- Delivery: `encraw` FLAC/AAC as `proxied`, decrypted in the plugin with
  AES-128-CTR seeked to the exact byte offset of each `read`; `raw` MP3 as
  `http`. The file-info cache is keyed by account.
- Mixes: for a linked account, lists My Wave (`st.user.onyourwave`) first,
  generated playlists from `/landing3?blocks=personalplaylists` (`pl.<uid>.<kind>`),
  and stations from `/rotor/stations/dashboard` (`st.<type>.<tag>`). Optional
  shelves drop out on non-auth errors; without an account returns an empty list.
  `station` maps `st.<type>.<tag>` to the rotor station `<type>:<tag>`.
  Generated playlist entries are unverified against a live account in this task.
- Long hex literals in `sign.rs` tests are public test vectors, not keys.
- Some catalog regions need `TIMBRE_PROXY_URL` (CIS egress).
