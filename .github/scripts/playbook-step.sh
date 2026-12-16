#!/usr/bin/env bash
# Print a playbook section's bash blocks, as written: a numbered step's, all numbered steps' with "all", or the
# section's own, outside any step, with "flat".
set -euo pipefail

playbook=${1:?usage: playbook-step.sh PLAYBOOK HEADING STEP|all|flat}
heading=${2:?usage: playbook-step.sh PLAYBOOK HEADING STEP|all|flat}
n=${3:?usage: playbook-step.sh PLAYBOOK HEADING STEP|all|flat}
awk -v heading="$heading" -v n="$n" '/^## /{on = $0 == heading} on && /^[0-9]+\. /{s = $1 + 0}
  on && code && /^ *```$/{code = 0; next} on && code{print substr($0, indent + 1)}
  on && /^ *```bash$/{indent = index($0, "`") - 1; code = n == "flat" ? indent == 0 : indent == 3 && (n == "all" || s == n)}' "$playbook"
