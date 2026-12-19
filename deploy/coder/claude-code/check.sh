#!/bin/sh
set -eu
# A short system prompt and no tools, so a small model's context and a CPU's prefill take the request. Any answer
# passes: what a small model says isn't the demo's to check. Lemonade's Messages API reports 0 output tokens, so
# modelUsage proves nothing.
status=0
result=$(claude -p "Reply with exactly one word: pong" --system-prompt "Reply with exactly one word." --tools "" \
  --output-format json < /dev/null) || status=$?
printf '%s\n' "$result" | python3 -c '
import json, os, sys
status = int(sys.argv[1])
model = os.environ["ANTHROPIC_MODEL"]
try:
    result = json.load(sys.stdin)
except json.JSONDecodeError:
    sys.exit(f"claude exited {status} without its JSON result")
answer = result.get("result") or ""
print(f"{model} answered {answer!r}", flush=True)
if status or result.get("is_error") or not answer.strip():
    sys.exit(f"claude exited {status}; Claude Code needs a nonempty answer from {model}")
' "$status"
