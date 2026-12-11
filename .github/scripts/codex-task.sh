#!/usr/bin/env bash
# Codex, in a workspace from the agents template and with its settings, fixes the code a failing test covers in a
# new repository, through the gateway. Its change leaves the test alone, the test then passes, and Codex's own
# record shows it ran the test. Run it with Coder's CLI signed in, as demo.sh leaves it.
set -euo pipefail

usage='usage: codex-task.sh CODER WORKSPACE'
coder=${1:?$usage}
workspace=${2:?$usage}
out=$(mktemp -d)

# Codex's events on standard output; the rest on standard error. Codex reads a piped standard input as more of
# its prompt, and here that's this script, so it gets none.
status=0
"$coder" ssh "$workspace" -- bash -s >"$out/events.jsonl" <<'EOF' || status=$?
set -euo pipefail
cd "$(mktemp -d)"
git init -q
cat > calc.py <<'PY'
def add(a, b):
    return a - b
PY
cat > test_calc.py <<'PY'
from calc import add


def test_add():
    assert add(2, 3) == 5
PY
git add .
git -c user.name=ci -c user.email=ci@example.com commit -qm 'A failing test'
if python3 -m pytest -q >&2; then
  echo "the test passed before Codex ran, so it shows nothing" >&2
  exit 1
fi
timeout 900 codex exec --json --dangerously-bypass-approvals-and-sandbox \
  'python3 -m pytest fails in this repository. Fix calc.py so that it passes, then run python3 -m pytest to check.' </dev/null
git diff >&2
git diff --quiet test_calc.py || { echo "Codex changed the test" >&2; exit 1; }
! git diff --quiet calc.py || { echo "Codex didn't change calc.py" >&2; exit 1; }
python3 -m pytest -q >&2
EOF

jq -c 'select(.type == "item.completed") | .item | {type, command, exit_code, text: (.text // "" | .[:200])}
  | with_entries(select(.value != null))' "$out/events.jsonl"
[ "$status" = 0 ] || { echo "The task failed in the workspace, as above" >&2; exit 1; }
jq -se 'any(.[]; .type == "item.completed" and .item.type == "command_execution" and .item.exit_code == 0 and
  (.item.command | test("pytest")))' "$out/events.jsonl" >/dev/null ||
  { echo "Codex didn't run the test, or it didn't pass" >&2; exit 1; }
echo "Codex fixed the code through the gateway, and the test passes."
