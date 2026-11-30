# Private inference gateway (payments deferred)

Goal: separate personal inference from the old user database and portal,
without changing the existing dev deployment or client configuration.

Use the existing data-plane binary `relay-proxy`, with a new owner-only
instance directory (0700). Supply a gateway.toml and models.toml as regular
files under the directory, with absolute storage.db_path set to personal.db
in that directory and storage.models_file pointing to its models.toml.
Copy the i18n files separately. Set server.bind to a loopback address,
security.trusted_proxies to [], require_paid_wallet to true, and a bounded
max_rpm_per_ip. The proxy does not expose payment or portal admin endpoints.

Configure independently authorized upstream credentials as environment
variables referenced by the enabled channels in models.toml. Only explicitly
zero-rated free token aliases are accepted in this first private mode.
Verify actual provider pricing/availability before configuration; the local
pricing flag alone is not proof that the provider is free. No credentials
or accounts are copied from the old database.

Run `relay-proxy --init-private INSTANCE_DIR` once, then
`relay-proxy --private INSTANCE_DIR`. The scoped API key is written to api-key
with mode 0600, not printed. Use a trusted local connection or SSH tunnel;
do not publicly expose an unverified instance. Existing database/key files
are refused at initialization. Newly issued keys use OS cryptographic random
bytes rather than predictable account/name/timestamp input.

Verification: build relay-proxy, then run
`python3 scripts/test-private-gateway.py PATH_TO_RELAY_PROXY`.
The test uses two temporary databases and a local mock upstream. It verifies
cross-instance key isolation, authentication, no reinitialization, unknown
model rejection, Chat/SSE and Anthropic JSON Schema/SSE. Full workspace tests:
790 passed, zero failed, one ignored. No actual provider inference or payment
was performed. Existing dev has no independent environment-configured free
upstream credential; real private deployment remains blocked until supplied.

Rollback: discard the new instance directory only after its owner confirms;
no migration or change to the old database. Monthly cards, payment flows,
all-endpoint failover and public exposure are explicitly deferred.
