# Model-scoped cooldown and HTTP 429 Retry-After passthrough

Goal: stop single-model upstream HTTP 429 throttling from locking sibling
models on the same channel, and return standard HTTP 429 with `Retry-After`
so clients back off cleanly instead of triggering rapid 502 retry storms or
client-side circuit breakers.

Design & Why:
- Cooldown scope: upstream HTTP 429 now cools down `{channel_id}:{upstream_model}`
  rather than the entire channel, so sibling models on the same channel (e.g.
  `free:gemini-3.1-flash-lite` or `free:gemma-4-*` on `gemini-aistudio-free`)
  remain callable. Channel-wide faults (`401`/`402`/`403`/`5xx`/timeouts) still
  cool the entire channel and return HTTP 502 (`upstream_failed`).
- Dynamic `Retry-After`: numeric `Retry-After` delay-seconds from upstream are
  respected directly (clamped to `1..=600` seconds) without forcing a 30/60s
  floor; missing or non-numeric values fall back to a shorter 15s default.
  Active cooldowns are never shortened by concurrent failures.
- HTTP 429 passthrough: `RelayError::UpstreamBackoff` maps to HTTP `429` with
  error code `upstream_rate_limited` and a `Retry-After` response header
  reflecting remaining cooldown seconds, while preserving distinct semantics
  from local caller `RateLimited` (opt-in free fallback still retries
  `UpstreamBackoff`, never caller `RateLimited`).
- Native Claude/Responses routes (`open_claude_native_request`,
  `open_responses_request`) also participate in model-scoped 429 cooldown.
- Zero-trust validation, key scopes, billing pre-hold/refund (0 charged), and
  i18n compatibility with older TOML files are preserved.

Tests:
- `relay-engine` unit tests verify non-shortening backoff, sibling-model
  isolation on shared channels, channel-fault 502 behavior, and `Retry-After`
  parsing/clamping.
- `relay-server` HTTP tests verify `429` + `Retry-After` passthrough, local
  short-circuit during cooldown without re-hitting upstream, sibling model 200
  on the same channel, opt-in free fallback compatibility, and 0 credits
  charged.

Rollback: restore the previous backend binary and `config/i18n/*.toml` (or
revert this commit). No database or gateway config migration is required.
