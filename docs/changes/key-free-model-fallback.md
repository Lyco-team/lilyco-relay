# Opt-in free model fallback

Each active API key starts with fallback disabled. The owner can save an ordered
list of at most three free model aliases in the token manager or via
`PUT /api/v1/keys/{id}/fallback` with `{"models":["free:example"]}`.
An empty list disables fallback. Existing keys are not modified by migration.

The server validates the current catalog, zero rates, token billing, key scope
and IP restrictions. Retry candidates are from distinct channels and are used
only on known availability failures before downstream output starts. The single
zero-cost reservation is reused, and settlement records the selected model.
This phase deliberately excludes tool histories, JSON Schema, images and
reasoning controls because compatible model capabilities are not yet verified.
Native provider routes are unchanged. No paid fallback is implemented.

Tests use local upstream and portal fixtures, including opt-in/opt-out, another
owner, invalid model, direct 429, channel cooldown, streaming, actual model
usage, zero charges and preservation of the structured-output boundary.
Rollback: restore the previous backend and web assets. The additive policy table
can remain in the database; old binaries ignore it.
