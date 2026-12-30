#!/usr/bin/env python3
"""A warm agent sandbox's key: trades the pod's projected token for its claim's key at the gateway's /sandbox/key.

Beside the key sidecar's Envoy, in the one volume they share, it writes the key Envoy injects: empty until a claim
holds the pod, then the claim's key, asked for again before it expires. GAS's own containers never see either. It asks
only once the claim's label reaches the pod, so a waiting pod costs the gateway nothing.
"""

import argparse
import datetime
import json
import os
import pathlib
import ssl
import sys
import time
import urllib.error
import urllib.request

# The label a claim gives its pod, as the Downward API writes it.
CLAIMED = 'l8s.lemonade-server.ai/claimed="true"'
# How long before a key's expiry a new one is asked for, and how long an unclaimed or refused pod waits.
RENEW_BEFORE = 600
UNCLAIMED_WAIT = 2
BUSY_WAIT = 30
# How often a held key is checked at the gateway, so one a changed claim ended is replaced within minutes.
RECHECK = 300


def due(expires_at: str, now: float) -> bool:
    """Whether a key expiring at `expires_at` is due for renewal."""
    return now >= datetime.datetime.fromisoformat(expires_at).timestamp() - RENEW_BEFORE


def wait_after(status: int, expires_at: str | None, now: float) -> float | None:
    """Seconds until the next check after an answer of `status`, or None for a refusal that asking again won't change."""
    if status == 200 and expires_at:
        expiry = datetime.datetime.fromisoformat(expires_at).timestamp()
        return max(min(expiry - RENEW_BEFORE - now, RECHECK), UNCLAIMED_WAIT)
    if status == 409:
        return UNCLAIMED_WAIT
    if status in (429, 503):
        return BUSY_WAIT
    # A claim the gateway refused may be changed back; nothing else asking again won't change.
    if status == 403:
        return RECHECK
    return None


def claimed(labels: pathlib.Path) -> bool:
    """Whether a claim has labelled the pod, by its labels as the Downward API writes them."""
    return CLAIMED in labels.read_text().splitlines()


def write_key(path: pathlib.Path, key: str) -> None:
    """Replaces the key at `path` whole, so Envoy never reads half of one."""
    part = path.with_name(f".{path.name}.part")
    part.write_text(key)
    part.chmod(0o600)
    os.replace(part, path)


def ask(url: str, token: str, context: ssl.SSLContext) -> tuple[int, dict]:
    request = urllib.request.Request(url, method="POST", headers={"authorization": f"Bearer {token}"}, data=b"")
    try:
        with urllib.request.urlopen(request, timeout=30, context=context) as answer:
            return answer.status, json.load(answer)
    except urllib.error.HTTPError as refused:
        return refused.code, json.loads(refused.read() or b"{}")


def works(url: str, key: str, context: ssl.SSLContext) -> bool:
    """Whether the gateway still takes `key`: its Session may have ended with a changed claim."""
    request = urllib.request.Request(url, headers={"authorization": f"Bearer {key}"})
    try:
        with urllib.request.urlopen(request, timeout=30, context=context):
            return True
    except urllib.error.HTTPError as refused:
        return refused.code != 401


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--url", required=True, help="the gateway's /sandbox/key")
    parser.add_argument("--ca", required=True, type=pathlib.Path, help="the gateway's CA")
    parser.add_argument("--token", required=True, type=pathlib.Path, help="the pod's projected token")
    parser.add_argument("--key", required=True, type=pathlib.Path, help="where Envoy reads the key")
    parser.add_argument("--labels", required=True, type=pathlib.Path, help="the pod's labels, from the Downward API")
    args = parser.parse_args()
    if not args.key.exists():
        write_key(args.key, "")
    context = ssl.create_default_context(cafile=str(args.ca))
    while not claimed(args.labels):
        time.sleep(UNCLAIMED_WAIT)
    models = args.url.removesuffix("/sandbox/key") + "/v1/models"
    expires_at = None
    while True:
        try:
            if expires_at and not due(expires_at, time.time()) and works(models, args.key.read_text(), context):
                time.sleep(RECHECK)
                continue
            status, body = ask(args.url, args.token.read_text().strip(), context)
        except (OSError, ValueError) as e:
            print(f"keyfetch: {e}", file=sys.stderr, flush=True)
            time.sleep(BUSY_WAIT)
            continue
        if status == 200:
            write_key(args.key, body["key"])
            expires_at = body["expires_at"]
            print(f"keyfetch: a key, until {body['expires_at']}", flush=True)
        wait = wait_after(status, body.get("expires_at"), time.time())
        if wait is None:
            print(f"keyfetch: refused, {status}: {body.get('error', body)}", file=sys.stderr, flush=True)
            return 1
        time.sleep(wait)


if __name__ == "__main__":
    sys.exit(main())
