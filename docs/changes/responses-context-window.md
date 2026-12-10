# Responses context-window errors

A request that exceeds the model’s context window needs compaction before retry. The relay classifies recognized upstream HTTP 400 envelopes as `context_length_exceeded` and returns HTTP 400 so the client can compact and retry.

The relay inspects up to 8 KiB of the error envelope. The public response uses the relay’s own text because the upstream can include user input in its error. Other upstream HTTP 400 responses retain a separate invalid-input code. HTTP 401 and 403 remain access errors.
