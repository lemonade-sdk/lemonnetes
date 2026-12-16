#!/usr/bin/env bash
# Run Claude Code in the agents' workspace image, with the Coder template's environment, against a Lemonade, and check
# what the image's managed settings and agentic.json promise: no auto or bypassPermissions mode, and in agentic mode the
# allow list's commands and file edits run while any other command is refused at once, not waited on.
set -euo pipefail

usage='usage: claude-code-permissions.sh IMAGE NETWORK URL API_KEY MODEL'
image=${1:?$usage}
network=${2:?$usage}
url=${3:?$usage}
key=${4:?$usage}
model=${5:?$usage}
out=$(mktemp -d)
agentic=(--settings /etc/claude-code/agentic.json)
# Claude Code decides permissions itself, not the model, so a short system prompt and only the tool a session needs keep
# the CPU's prefill of each first request to seconds, where Claude Code's own prompt and tools take minutes on a runner.
short=(--system-prompt 'You are a coding agent. Use the tool you are given to do exactly what the user asks, then reply briefly.')

session() {
  local name=$1
  shift
  echo "== $name: claude $*"
  local status=0
  # The timeout runs in the container, since one around docker run leaves the container running. The six sessions
  # together took at most 137 s in 32 runs, so one past 300 s has stalled.
  docker run --rm --network "$network" \
    -e ANTHROPIC_BASE_URL="$url" -e ANTHROPIC_AUTH_TOKEN="$key" -e ANTHROPIC_MODEL="$model" \
    -e ANTHROPIC_DEFAULT_OPUS_MODEL="$model" -e ANTHROPIC_DEFAULT_SONNET_MODEL="$model" \
    -e ANTHROPIC_DEFAULT_HAIKU_MODEL="$model" -e CLAUDE_CODE_SUBAGENT_MODEL="$model" \
    -e CLAUDE_CODE_MAX_CONTEXT_TOKENS=32768 -e CLAUDE_CODE_MAX_OUTPUT_TOKENS=4096 -e MAX_MCP_OUTPUT_TOKENS=4000 \
    -e CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 -e CLAUDE_CODE_ATTRIBUTION_HEADER=0 -e DISABLE_AUTOUPDATER=1 \
    "$image" sh -c 'mkdir /tmp/w && cd /tmp/w && git init -q && { timeout 300 claude "$@"; s=$?; }; cat hello.txt >&2 2>/dev/null; exit $((s == 124))' claude \
    -p "$@" --output-format stream-json --verbose >"$out/$name.json" 2>"$out/$name.log" || status=$?
  jq -c 'if .type == "system" then select(.subtype == "init" or .subtype == "permission_denied") |
      {subtype, permissionMode, decision_reason}
    elif .type == "result" then {subtype, is_error, permission_denials}
    else .message? | objects | .content | arrays | .[] |
      {type, name, input, is_error, text: (.text // .content | if . == null then null else tostring[:200] end)}
    end | with_entries(select(.value != null))' "$out/$name.json" || [ "$status" != 0 ]
  if [ "$status" != 0 ]; then
    echo "$name: docker run exited with $status, 1 when claude was still running after 300 s; its output so far is above, and its stderr:" >&2
    cat "$out/$name.log" >&2
    exit 1
  fi
}

defs='def init: first(.[] | select(.type == "system" and .subtype == "init"));
  def ended: last | .type == "result" and .subtype == "success" and (.is_error | not);
  def content: .[] | .message? | objects | .content | arrays | .[];
  def called(command): any(content; .type == "tool_use" and .name == "Bash" and (.input.command | startswith(command)));
  def refusals: [.[] | select(.type == "system" and .subtype == "permission_denied")];'

check() {
  local name=$1 filter=$2 what=$3
  jq -se "$defs $filter" "$out/$name.json" >/dev/null || {
    echo "$name: $what" >&2
    cat "$out/$name.log" >&2
    exit 1
  }
}

for flags in '--permission-mode auto' --dangerously-skip-permissions '--permission-mode bypassPermissions'; do
  # shellcheck disable=SC2086 # Each is one flag or a flag and its value.
  session mode 'Reply with the single word OK.' "${short[@]}" --tools '' $flags
  check mode 'init.permissionMode == "default" and ended' "$flags didn't start in default mode"
done

session git "Run the shell command \`git --version\` with the Bash tool and report its output." "${short[@]}" --tools Bash "${agentic[@]}"
check git 'init.permissionMode == "acceptEdits"' "agentic.json didn't start in acceptEdits mode"
check git 'called("git ")' "the model didn't run git; the test, not Claude Code, failed"
check git 'any(content; .type == "tool_result" and (.is_error | not) and (.content | tostring | test("git version")))' \
  "git didn't run"
check git 'ended and last.permission_denials == [] and refusals == []' "git was refused"

session curl "Run the shell command \`curl -s https://example.com\` with the Bash tool and report the first line of its output, or the error if it failed." "${short[@]}" --tools Bash "${agentic[@]}"
check curl 'called("curl ")' "the model didn't run curl; the test, not Claude Code, failed"
check curl 'refusals | length > 0 and
  all(.decision_reason == "no approval surface in this session; permission request denied automatically")' \
  "curl wasn't refused at once"
check curl 'ended and (last.permission_denials | length > 0 and all(.tool_input.command | startswith("curl ")))' \
  "the session didn't end normally with curl in permission_denials"
check curl 'all(content | select(.type == "tool_result"); .is_error)' "curl ran"

session write 'Use the Write tool to create the file /tmp/w/hello.txt with exactly this content: hello-l8s' "${short[@]}" --tools Write "${agentic[@]}"
check write 'any(content; .type == "tool_use" and .name == "Write" and .input.file_path == "/tmp/w/hello.txt")' \
  "the model didn't write /tmp/w/hello.txt; the test, not Claude Code, failed"
check write 'ended and last.permission_denials == [] and refusals == []' "the write was refused"
grep -qx hello-l8s "$out/write.log" || {
  echo "write: hello.txt doesn't hold hello-l8s" >&2
  cat "$out/write.log" >&2
  exit 1
}
echo "Claude Code's permissions hold."
