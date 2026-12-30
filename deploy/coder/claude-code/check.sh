#!/bin/sh
set -eu
# Codex with the template's config and its own prompt and tools, namespaces of them included, all of which the gateway
# must take.
status=0
log=$(mktemp)
events=$(codex exec --json --skip-git-repo-check "Reply with exactly one word: pong" < /dev/null 2> "$log") || status=$?
cat "$log" >&2
# The gateway's /v1/models is OpenAI's list, not Codex's own catalog, which Codex reads unless its provider has an
# env_key.
if grep -q 'failed to refresh available models' "$log"; then
  echo "Codex read the gateway's /v1/models as its model catalog; its provider needs env_key" >&2
  exit 1
fi
printf '%s\n' "$events" | python3 -c '
import json, os, sys
status = int(sys.argv[1])
model = os.environ["ANTHROPIC_MODEL"]
events = [json.loads(line) for line in sys.stdin if line.startswith("{")]
answer = "".join(e["item"].get("text") or "" for e in events
                 if e.get("type") == "item.completed" and e["item"].get("type") == "agent_message")
print(f"{model} answered Codex {answer!r}", flush=True)
if status or not answer.strip() or not any(e.get("type") == "turn.completed" for e in events):
    print(json.dumps(events)[-2000:], file=sys.stderr)
    sys.exit(f"codex exited {status}; Codex needs a nonempty answer from {model}")
' "$status"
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
