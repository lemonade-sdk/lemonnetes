#!/usr/bin/env bash
# Checks a release's version, and finds the latest release, in SemVer's order: sort -V puts ~ before anything, so with
# - as ~, 0.1.0-alpha < 0.1.0-alpha.1 < 0.1.0-alpha.10 < 0.1.0.
set -euo pipefail
shape='0\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-alpha(\.[1-9][0-9]*)?)?'
case ${1-} in
  check)
    grep -qEx "$shape" <<< "$2" || { echo "::error::$2 isn't 0.MINOR.PATCH-alpha.N, with N from 1, or 0.MINOR.PATCH"; exit 1; } ;;
  latest)
    sed -nE "s:.*refs/tags/v($shape)\$:\1:p" | sed 's/-/~/' | sort -V | sed 's/~/-/' | tail -n 1 ;;
  at-least)
    bash "$0" check "$2"
    bash "$0" check "$3"
    [ "$(printf '%s\n' "$2" "$3" | sed 's/-/~/' | sort -V | sed 's/~/-/' | head -n 1)" = "$3" ] ||
      { echo "::error::$2 comes before the latest release, $3"; exit 1; } ;;
  *)
    echo "usage: $0 check <version> | latest < <git ls-remote's tags> | at-least <version> <latest>" >&2
    exit 2 ;;
esac
