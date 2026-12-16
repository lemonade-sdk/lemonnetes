#!/bin/sh
set -eu
# A short system prompt and no tools, so a small model's context and a CPU's prefill take the request.
answer=$(claude -p "Reply with exactly one word: pong" --system-prompt "Reply with exactly one word." --tools "")
echo "$answer"
[ "$(printf '%s' "$answer" | tr '[:upper:]' '[:lower:]' | tr -cd '[:lower:]')" = pong ]
