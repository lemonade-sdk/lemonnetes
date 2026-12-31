#!/usr/bin/env bash
# Downloads URL to OUT, trying a failed or stalled transfer again, and fails unless OUT has the SHA-256 given.
set -euo pipefail

usage='usage: fetch.sh URL SHA256 OUT'
# Windows' curl, on schannel, fails when a certificate's revocation server is out of reach, which best effort lets
# pass; a revoked certificate still fails.
revocation=()
[ "${OS:-}" != Windows_NT ] || revocation=(--ssl-revoke-best-effort)
curl ${revocation[@]+"${revocation[@]}"} -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o "${3:?$usage}" "${1:?$usage}"
echo "${2:?$usage}  $3" | sha256sum -c -
