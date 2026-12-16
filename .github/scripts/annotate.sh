#!/usr/bin/env bash
# Prints its input as one annotation on the run's page, which anyone can read without signing in, unlike the log,
# after a first line, if given. The runner keeps an annotation's first 4,096 characters, so it keeps the input's
# last lines that fit in fewer.
set -euo pipefail

usage='usage: annotate.sh error|warning TITLE [FIRST-LINE] < text'
level=${1:?$usage}
title=${2:?$usage}
first=${3:-}
case "$level" in error | warning) ;; *) echo "$usage" >&2; exit 2 ;; esac
scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# Masks what tests/conftest.py's annotate masks, lines naming a credential as redact-credentials.sh does, and,
# since a line cut at 300 characters can end inside a key, any part of a key: whatever follows l8s- or l8s_, any
# run of 8 hex digits, and what follows a bearer or an api_key. Runs of spaces, which line up columns in the log
# but not on the run's page, shrink to two.
text=$({ [ -z "$first" ] || echo "$first"; tr -d '\r'; } | cut -c 1-300 | bash "$scripts/redact-credentials.sh" |
  sed -E "s/l8s[-_][^[:space:]'\"]*/<redacted>/g
    s/([Bb][Ee][Aa][Rr][Ee][Rr])[[:space:]]+[^[:space:]]+/\\1 <redacted>/g
    s/([Aa][Pp][Ii][-_]?[Kk][Ee][Yy][\"']?[[:space:]]*[:=][[:space:]]*[\"']?)[^\"'[:space:],}]+/\\1<redacted>/g
    s/[0-9a-fA-F]{8,}/<redacted>/g
    s/ {3,}/  /g")
if [ -n "$first" ]; then
  first=${text%%$'\n'*}
  text=${text#"$first"}
  text=${text#$'\n'}
fi
while [ "$((${#first} + ${#text}))" -gt 3900 ]; do
  text=${text#*$'\n'}
done
text=${first:+$first$'\n'}$text

title=${title//%/%25}
title=${title//$'\n'/ }
title=${title//:/%3A}
title=${title//,/%2C}
text=${text//%/%25}
text=${text//$'\n'/%0A}
# On a line of its own, since the output before it may end without a newline.
printf '\n::%s title=%s::%s\n' "$level" "$title" "${text:-(nothing)}"
