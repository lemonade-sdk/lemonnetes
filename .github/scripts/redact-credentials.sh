#!/usr/bin/env bash
# Rancher Desktop logs the Docker config it writes, with the runner's Docker Hub credential in it. This
# replaces each line that names a credential, in JSON, escaped JSON, or JavaScript's printed objects, with
# one saying so, whatever escaping its value holds: in place in each file named, or from stdin to stdout.
set -euo pipefail

redact='/(auth|identitytoken|registrytoken|password)\\*["'\'']?[[:space:]]*:/c\<a line naming a credential, redacted>'
if [ $# -gt 0 ]; then
  files=("$@")
  # Git Bash's sed -i fails, with status 4, on a Windows path; cygpath gives it the POSIX form.
  if command -v cygpath > /dev/null; then
    mapfile -t files < <(cygpath -u "$@")
  fi
  sed -E -i "$redact" "${files[@]}"
else
  sed -E "$redact"
fi
