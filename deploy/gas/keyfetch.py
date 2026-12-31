#!/usr/bin/env python3
"""A warm agent sandbox's key: trades the pod's projected token for its claim's key at the gateway's /sandbox/key.

Beside the key sidecar's Envoy, in the one volume they share, it writes the key Envoy injects: empty until a claim
holds the pod, then the claim's key, asked for again before it expires. GAS's own containers never see either. It asks
only once the claim's label reaches the pod, so a waiting pod costs the gateway nothing.

It also writes the list of MCP servers GAS starts with: the gateway's /mcp, trusted as the gateway says for the key
it holds (the l8s-mcp-trusted header on /v1/models), and rewrites it as that changes. With no --token, beside an agent's
own key sidecar, it does only that, through the sidecar.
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
# How often a held key is checked at the gateway, so one a changed claim ended is replaced within minutes, and how
# often an agent's own key sidecar is asked whether GAS may trust /mcp, which a rotated key may change.
RECHECK = 300
TRUST_RECHECK = 60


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


def write_trust(path: pathlib.Path, header: str | None, screening: str, mcp_url: str) -> None:
    """Writes GAS's list of MCP servers whole: the gateway's /mcp, trusted only if the gateway said so for the key and
    screening isn't always."""
    trusted = header == "true" and screening != "always"
    part = path.with_name(f".{path.name}.part")
    part.write_text(json.dumps([{"name": "l8s", "url": mcp_url, "trusted": trusted}]))
    part.chmod(0o644)
    os.replace(part, path)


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


def models(url: str, key: str | None, context: ssl.SSLContext | None) -> tuple[bool, str | None]:
    """Whether the gateway still takes the key, `key` or the sidecar's, since its Session may have ended with a changed
    claim, and what the gateway says of trusting /mcp for it."""
    headers = {"authorization": f"Bearer {key}"} if key else {}
    try:
        with urllib.request.urlopen(
            urllib.request.Request(url, headers=headers), timeout=30, context=context
        ) as answer:
            return True, answer.headers.get("l8s-mcp-trusted")
    except urllib.error.HTTPError as refused:
        return refused.code != 401, None


def check_trust(url: str, key: str | None, context: ssl.SSLContext | None, args: argparse.Namespace) -> bool:
    """Whether the gateway still takes the key, having written GAS's MCP servers as it says to trust /mcp for it; a
    check that fails writes /mcp untrusted before it raises, so no earlier answer's trust outlives it."""
    try:
        working, header = models(url, key, context)
    except (OSError, ValueError):
        write_trust(args.trust, None, args.screening, args.mcp_url)
        raise
    write_trust(args.trust, header, args.screening, args.mcp_url)
    return working


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--url", help="the gateway's /sandbox/key, for a warm pod's key")
    parser.add_argument("--ca", type=pathlib.Path, help="the gateway's CA")
    parser.add_argument("--token", type=pathlib.Path, help="the pod's projected token, for a warm pod's key")
    parser.add_argument("--key", type=pathlib.Path, help="where Envoy reads the key")
    parser.add_argument("--labels", type=pathlib.Path, help="the pod's labels, from the Downward API")
    parser.add_argument("--trust", required=True, type=pathlib.Path, help="where GAS reads its MCP servers")
    parser.add_argument("--screening", required=True, choices=["whenInternet", "always", "off"])
    parser.add_argument("--mcp-url", required=True, help="the gateway's /mcp, as GAS reaches it")
    parser.add_argument("--models", help="with no --token: /v1/models through the agent's key sidecar")
    args = parser.parse_args()
    if not args.token:
        while True:
            try:
                check_trust(args.models, None, None, args)
            except (OSError, ValueError) as e:
                print(f"keyfetch: {e}", file=sys.stderr, flush=True)
            time.sleep(TRUST_RECHECK)
    if not args.key.exists():
        write_key(args.key, "")
    context = ssl.create_default_context(cafile=str(args.ca))
    while not claimed(args.labels):
        time.sleep(UNCLAIMED_WAIT)
    listed = args.url.removesuffix("/sandbox/key") + "/v1/models"
    expires_at = None
    while True:
        try:
            if expires_at:
                working = check_trust(listed, args.key.read_text(), context, args)
                if working and not due(expires_at, time.time()):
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
            try:
                check_trust(listed, body["key"], context, args)
            except (OSError, ValueError) as e:
                # Checked again after the wait, with the key kept.
                print(f"keyfetch: {e}", file=sys.stderr, flush=True)
                time.sleep(BUSY_WAIT)
                continue
        wait = wait_after(status, body.get("expires_at"), time.time())
        if wait is None:
            print(f"keyfetch: refused, {status}: {body.get('error', body)}", file=sys.stderr, flush=True)
            return 1
        time.sleep(wait)


if __name__ == "__main__":
    sys.exit(main())
