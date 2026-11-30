# Native structured output

Preserve explicitly supplied Anthropic JSON Schema output contracts when using
the dedicated Gemini native or Responses channel. Responses receives
`text.format` with schema, name and strict; Gemini receives
`generationConfig.responseMimeType` and `responseJsonSchema`. The exact schema
is forwarded, not inferred or replaced. Gemini schema plus tools remains
unsupported until the combined feature is verified. Other previously rejected
thinking/effort and unknown protocol fields remain rejected.

Mock converter and HTTP tests verify both adapters, returned text and one
ledger settlement. This does not establish support for every real upstream
model, recover schemas stripped by external clients, or change automatic
tool approval, model permissions, or the opt-in free failover boundary.

Rollback: restore the prior server binary; no database migration.
