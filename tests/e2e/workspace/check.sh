#!/bin/sh
# In a workspace, with the variables and the key file the template sets: a streamed Messages API request with
# one tool, as an agent sends it, through the gateway.
set -eu
request=$(jq -n --arg model "$ANTHROPIC_MODEL" '{
  model: $model,
  max_tokens: 2048,
  temperature: 0,
  stream: true,
  tools: [{
    name: "read_file",
    description: "Read a file in the workspace.",
    input_schema: {type: "object", properties: {path: {type: "string"}}, required: ["path"]}
  }],
  messages: [{role: "user", content: "Reply with exactly one word: pong"}]
}')
# The key reaches curl on stdin, not in its arguments, which any process in the workspace can list.
stream=$(printf 'Authorization: Bearer %s\n' "$(cat /etc/l8s/key)" |
  curl -sS -N --fail-with-body --max-time 300 --cacert "$NODE_EXTRA_CA_CERTS" -H @- \
  -H "anthropic-version: 2023-06-01" -H "Content-Type: application/json" -d "$request" "$ANTHROPIC_BASE_URL/v1/messages")
summary=$(printf '%s\n' "$stream" | sed -n 's/^data: //p' | jq -s -c '{
  text: map(select(.type == "content_block_delta" and .delta.type == "text_delta") | .delta.text) | join(""),
  stop_reason: map(select(.type == "message_delta") | .delta.stop_reason) | last,
  events: map(.type) | unique
}')
echo "$summary"
printf '%s' "$summary" | jq -e '(.text | ascii_downcase | gsub("[^a-z]"; "")) == "pong" and any(.events[]; . == "message_stop")' >/dev/null
