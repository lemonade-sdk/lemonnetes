#!/bin/sh
# refusals.sh CHART: helm template refuses the values of each line of tests/refusals.txt, saying what the line says.
set -u
cd "$1" || exit 1
values=$(mktemp)
failed=0
while IFS='	' read -r want row flags; do
  case $want in '#'* | '') continue ;; esac
  printf '%s' "$row" > "$values"
  # shellcheck disable=SC2086 # the line's own helm template arguments, a word each
  if said=$(helm template . --name-template lemonade --namespace lemonade -f tests/refusals.base.yaml $flags -f "$values" 2>&1); then
    echo "rendered, not refused: $row"
    failed=1
  elif ! printf '%s' "$said" | grep -qF -- "$want"; then
    printf 'said %s\nnot: %s\n' "$(printf '%s' "$said" | head -n 3)" "$want"
    failed=1
  fi
done < tests/refusals.txt
rm "$values"
exit "$failed"
