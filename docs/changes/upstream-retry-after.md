# Upstream throttling backoff

Goal: reduce repeated requests to unavailable upstream channels and expose
their actual cooldown, without changing authorization, quotas or tool approval.

For OpenAI-compatible Chat Completions (streaming and nonstreaming), an
upstream HTTP 429 now preserves numeric Retry-After delay-seconds, with the
existing 30/60-second minimum. Invalid or HTTP-date values use the existing
minimum. Concurrent failures cannot shorten an active cooldown. The typed
backoff error retains the existing HTTP 502 and upstream_failed contract
and adds Retry-After to the response. A pinned free channel in cooldown
reports the remaining wait. Existing opt-in plain-text fallback remains
unchanged; no complex-request or safety-classifier fallback is introduced.

Tests cover direct 429, subsequent stream/nonstream calls, retained delay,
non-shortening cooldown, disabled alternate routing and zero debit.
This does not replenish provider quota or repair a client-side request
rejected before it reaches Relay.

Rollback: restore the previous backend binary. No data or config migration.
