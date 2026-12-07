#!/usr/bin/env bash
# Runs cargo test with these arguments. Each failing test, with where it panicked and why, also shows on the
# run's page, which anyone can read without signing in, unlike the log.
set -uo pipefail

log=$(mktemp)
cargo test "$@" 2>&1 | tee "$log"
status=${PIPESTATUS[0]}
if [ "$status" != 0 ]; then
  echo
  awk '
    /^thread .* panicked at /{
      test = $2; gsub("\047", "", test); at = $NF; sub(/:$/, "", at)
      getline why; gsub("%", "%25", why)
      print "::error title=" test " failed::" at ": " why
      named[test] = 1
    }
    /^test .* \.\.\. FAILED$/{ failed[$2] = 1 }
    END { for (test in failed) if (!(test in named)) print "::error title=" test " failed::it returned an error; the log says which" }
  ' "$log"
fi
rm -f "$log"
exit "$status"
