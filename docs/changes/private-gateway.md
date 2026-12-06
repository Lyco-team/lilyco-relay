# Private inference gateway & capability-aware availability-first failover

Goal: separate personal inference from the old user database and portal,
merge model-scoped 429 cooldown / HTTP 429 Retry-After passthrough from dev
(`9484780`), and enable capability-aware, availability-first automatic
failover for requests using `tools` and `json_schema`.

Design & Why:
- Explicit model capabilities (`ModelCapability` in `relay-core`): models in
  `models.toml` declare verified capabilities (`capabilities = ["tools",
  "json_schema", "vision", "reasoning"]`). Unverified capabilities are never
  guessed, so plain-text-only models are never selected for tool calls or
  structured outputs.
- Availability-first routing (`fallback.rs` + `UpstreamRouter::is_model_available`):
  candidate models matching the request's required capabilities are ordered
  with currently un-cooled models ahead of cooled ones, deduplicated by
  `(channel_id, upstream_model)` so sibling models on a shared channel can
  still fail over after a model-scoped 429.
- Private gateway bootstrap (`PrivateGateway::bootstrap`): preserves catalog
  declaration priority order and automatically wires `fallback_models` (up to
  4 models) onto the issued `private-api` key when multiple zero-rated models
  are configured.
- Zero-trust validation, key scopes, `0700`/`0600` file permissions, and zero
  paid debit are preserved.

Verification:
- `cargo check --workspace --locked` and `./scripts/test-workspace.sh`
- `python3 scripts/test-private-gateway.py target/debug/relay-proxy`

Rollback: discard the new instance directory or revert this commit; no
migration or change to the old database or dev deployment.
