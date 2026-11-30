#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "$BASH_SOURCE")/.." && pwd)"
cd "$ROOT"
YSM_ENGINE_DIR="$(printenv YSM_ENGINE_DIR || true)"

if [[ -n "$YSM_ENGINE_DIR" ]]; then
  ENGINE_DIR="$(realpath -m -- "$YSM_ENGINE_DIR")"
elif [[ -d "$ROOT/../ysm-web/engine" ]]; then
  ENGINE_DIR="$(realpath -- "$ROOT/../ysm-web/engine")"
else
  printf 'YSM engine not found. Set YSM_ENGINE_DIR to the installed ysm-web/engine directory.\n' >&2
  printf 'Expected sibling path: %s\n' "$ROOT/../ysm-web/engine" >&2
  printf 'Install the pinned worker from ysm-web/README.md before running the full workspace tests.\n' >&2
  exit 2
fi

if [[ ! -x "$ENGINE_DIR/.venv/bin/python" || ! -f "$ENGINE_DIR/generate.py" ]]; then
  printf 'YSM engine is incomplete: %s\n' "$ENGINE_DIR" >&2
  printf 'Expected executable: %s/.venv/bin/python\n' "$ENGINE_DIR" >&2
  printf 'Expected worker: %s/generate.py\n' "$ENGINE_DIR" >&2
  printf 'Follow the pinned setup instructions in ysm-web/README.md.\n' >&2
  exit 2
fi

export YSM_ENGINE_DIR="$ENGINE_DIR"
printf 'Using YSM engine: %s\n' "$YSM_ENGINE_DIR"
exec cargo test --workspace --locked "$@"
