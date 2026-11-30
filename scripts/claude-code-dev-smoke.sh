#!/usr/bin/env bash
set -Eeuo pipefail

BASE_URL="${ANTHROPIC_BASE_URL:-https://dev.lain42.top/relay}"
MODEL="${ANTHROPIC_MODEL:-free:gemma-4-31b}"
API_KEY="${ANTHROPIC_API_KEY:-}"
SENTINEL="LILYCO_RELAY_E2E_OK"

for command in claude curl jq; do
  command -v "$command" >/dev/null 2>&1 || {
    printf 'Required command not found: %s\n' "$command" >&2
    exit 2
  }
done

if [[ -z "$API_KEY" ]]; then
  cat >&2 <<EOF
ANTHROPIC_API_KEY is required.
Create a temporary dev Relay key restricted to ${MODEL}, with a small quota
and short expiry. Set it in your shell; do not paste the key into chat.
EOF
  exit 2
fi

CATALOG="$(mktemp)"
CONFIG_DIR="$(mktemp -d)"
OUTPUT="$(mktemp)"
trap 'rm -f "$CATALOG" "$OUTPUT"; rm -rf "$CONFIG_DIR"' EXIT

curl --connect-timeout 3 --max-time 10 -fsS \
  "${BASE_URL%/}/v1/models" -o "$CATALOG"

if ! jq -e --arg model "$MODEL" \
  '.data[] | select(.id == $model and .allow_free == true and .input_per_m == 0 and .output_per_m == 0)' \
  "$CATALOG" >/dev/null; then
  printf 'Refusing live smoke test: %s is not advertised as zero-rate allow_free.\n' "$MODEL" >&2
  exit 3
fi

# Isolate Claude Code from the user's normal settings and CC Switch local proxy.
export CLAUDE_CONFIG_DIR="$CONFIG_DIR"
export ANTHROPIC_BASE_URL="$BASE_URL"
export ANTHROPIC_API_KEY="$API_KEY"
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
unset ANTHROPIC_AUTH_TOKEN || true

set +e
claude --bare --print --no-session-persistence \
  --model "$MODEL" --output-format text \
  "Reply with exactly ${SENTINEL} and nothing else." >"$OUTPUT" 2>&1
STATUS=$?
set -e

sed -E 's/(sk-l42-|sk-ant-)[A-Za-z0-9_-]+/[REDACTED]/g' "$OUTPUT"
if [[ "$STATUS" -ne 0 ]]; then
  printf 'Claude Code exited with status %s.\n' "$STATUS" >&2
  exit "$STATUS"
fi
if ! grep -Fq "$SENTINEL" "$OUTPUT"; then
  printf 'Claude Code completed without the expected sentinel.\n' >&2
  exit 1
fi

printf 'Claude Code dev smoke passed: base=%s model=%s\n' "$BASE_URL" "$MODEL"
