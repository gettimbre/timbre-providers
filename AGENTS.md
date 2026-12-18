# timbre-providers

Out-of-process music provider plugins for Timbre. Each crate under `crates/`
builds one binary that the Timbre server spawns from
`[providers.plugins.<id>]` and talks to over the `timbre-provider-v1` framed
protocol on stdin/stdout. Every crate has its own AGENTS.md for what is
specific to it; this file holds what applies to all of them.

## The contract with the host

- The SDK (`timbre-provider-sdk`) owns framing, the handshake, `Ping`,
  cancellation, flow control and process cleanup. A plugin implements
  `ProviderHandler`: `hello()` describes it, `handle_request()` answers one
  request on its own worker thread.
- The SDK is pinned by `rev` in the root `Cargo.toml`. Bump it in its own
  commit and run `just ci`: the conformance tool is installed
  from the same rev, so a protocol change shows up there first.
- `hello()` declares capabilities, `config_fields` and `auth_hints`. A
  setting the plugin needs and does not have answers
  `PluginError::config_missing("TIMBRE_...")`, never a generic error.
- Errors are `PluginError { code, message, retryable, status }`. The status is
  a suggestion the host clamps to 400..=599; the host decides what reaches the
  user. `not_found` and `unavailable.{geo,removed,preview_only,drm}` belong to
  the closed set the server matches on: keep their spelling exact.
- Settings arrive as `TIMBRE_*` env vars at spawn. Account credentials arrive
  per request in `req.account`; a refreshed token goes back to the host
  through `CredentialsUpdated` and the host's compare-and-swap decides whether
  it sticks. A plugin never writes credentials to disk.
- `stdout` belongs to the protocol (the SDK redirects stray writes to
  stderr). stderr is captured by the host as `plugin.stderr` events.

## Stations and mixes

- `mixes` lists personal stations and generated playlists of this provider
  only. Build it with `timbre_provider_sdk::mixes`.
- Without an account it answers what works anonymously or an empty list,
  never `auth.required`: the host counts that against the circuit breaker.
- Station ids start with `st.` and match `[A-Za-z0-9._-]{1,128}`. An entry
  that cannot be opened is not listed.
- A station `session` carries all state and comes back from the client:
  validate it before it reaches a URL.

## Many users, one process

One plugin process serves every Timbre user linked to that provider.

- Anything derived from a credential (signed stream URLs, entitlement checks,
  tokens, library pages) is keyed by the account id. A cache keyed only by
  track id hands one user's entitlement to another.
- Every map that grows with requests has a cap and an eviction rule.
- No lock is held across a network call or a host round-trip. Per-account
  locks are fine; a process-wide lock around a token refresh stalls everyone.
- Recover a poisoned mutex with `unwrap_or_else(PoisonError::into_inner)`;
  `.lock().ok()` turns the cache off for the rest of the process.

## Timeouts and media agents

- API calls use an agent with `timeout_global` (about 20 to 25 s).
- Media bodies use a separate agent bounded on connect, response head and
  each read (`timeout_per_read`), with no global timeout: under host
  backpressure a proxied `read` can take minutes to drain, and a global
  timeout cuts it mid-track. bandcamp, qobuz, spotify, tidal and ytm have a
  test that a slow body outlives the API timeout; keep them, and add one
  when a crate gains proxied reads. yandex has proxied reads and no such
  test yet.
- Blocking futures (librespot) run under `tokio::time::timeout`.
- `TIMBRE_PROXY_URL` applies to both agents and to any child process.

## Credentials and origins

- An auth header or cookie goes only to the origin it belongs to. URLs that
  come from upstream JSON (cursors, `next_href`, manifest links) are checked
  against the configured API origin before they carry a token; a mismatch is
  refused, not followed without the header.
- Child processes (yt-dlp) start through `timbre_provider_sdk::spawn` so they
  die with the plugin. Secrets go to them through env, never argv.

## Secrets in output

- No `#[derive(Debug)]` on a struct that holds a token, cookie, app secret,
  signing key or signed URL; write `Debug` by hand with `[REDACTED]`, and add
  a test that the secret does not appear.
- Error messages are fixed text. Upstream error text, response bodies and
  URLs with query strings go to stderr at most, and never with credentials.
- Test fixtures use made-up values. Never paste a real token, cookie or
  signing key into a test, a commit or a log.

## Third-party client ids

Some plugins ship a public client id that the upstream's own app uses
(librespot's desktop id in provider-spotify, the desktop OAuth id in
provider-yandex). That is intended and overridable by env. It is one reason
this repo stays private; think before publishing it.

## Error codes

Each crate keeps the codes it emits in `src/codes.rs` as `pub(crate) const`
strings, and call sites use the constants. Shared spellings across crates:
`auth.required`, `auth.unauthorized`, `auth.forbidden`, `format.mismatch`,
`upstream.http`, `upstream.transport`, `upstream.decode`, `upstream.body`,
`upstream.rate_limited`, `upstream.short_body`, `upstream.size_unknown`. Reuse
one of these before inventing a new code.

## Tests

- `tests/mock_e2e` in each crate runs the real binary against a local mock
  upstream over the framed protocol, then runs `timbre-plugin-conformance
  --mock-network` against it. The conformance test fails when the tool is
  missing; it never skips.
- A behaviour change comes with a mock e2e or unit test that fails without
  it. Tests never reach the real upstream.
- Upstream fixtures are trimmed real shapes with fake ids and secrets.
- Upstream base-URL and origin overrides (`TIMBRE_*_BASE`, `*_ORIGIN`,
  `*_SITE_TEMPLATE`) are read only with the crate's non-default
  `mock-endpoints` feature, so a release build never sends a credential
  to a host from the environment. `mock_e2e` declares
  `required-features = ["mock-endpoints"]`; `just ci` runs the unit tests
  with and without it. A new override goes through the same gate and gets
  a unit test for both builds.

## Build and checks

- `just ci`: fmt, clippy `-D warnings` with the workspace lint set, cargo
  deny, unit tests with default features, then all tests with all features
  (installs the conformance tool first). CI runs the same. Release builds
  use default features only.
- `just conformance` alone installs `timbre-plugin-conformance` into
  `target/conformance`. `TIMBRE_CONFORMANCE_BIN` overrides the path.
- Working against an unreleased SDK: see README.md, "Local SDK".
- Lints forbid `unsafe`, `unwrap`, `expect`, `panic`, indexing, `print*` and
  `#[allow]` without a reason. Use `#[expect(..., reason = "...")]`.
- ASCII only in code, comments and commits.
