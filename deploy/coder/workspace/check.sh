#!/bin/sh
set -eu
prompt="Reply with exactly one word: pong"
claude=$(claude -p "$prompt")
echo "Claude Code: $claude"
# Codex reads a piped standard input as more of the prompt, and here that's the rest of this script.
codex=$(codex exec --skip-git-repo-check --ephemeral "$prompt" </dev/null)
echo "Codex: $codex"
for answer in "$claude" "$codex"; do
  [ "$(printf '%s' "$answer" | tr '[:upper:]' '[:lower:]' | tr -cd '[:lower:]')" = pong ]
done
