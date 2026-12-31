"""The host's GAS signer: alone holds the TPM, and signs GAS checkpoint digests for this host's GAS session pods.

A caller shows its pod's projected ServiceAccount token, with the audience gas-signer, which a TokenReview checks:
the ServiceAccount must be GAS's session pods', and the pod on this host. Each pod signs at most a few times a
minute, as GAS's checkpoints come, and every signature is logged with the pod that asked.
"""

import argparse
import json
import os
import pathlib
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

AUDIENCE = "gas-signer"
SERVICE_ACCOUNT = pathlib.Path("/var/run/secrets/kubernetes.io/serviceaccount")
POD_NAME = "authentication.kubernetes.io/pod-name"
POD_UID = "authentication.kubernetes.io/pod-uid"
NODE_NAME = "authentication.kubernetes.io/node-name"
# The longest a caller may take to send its request, the API server its TokenReview, and the TPM a signature.
READ_TIMEOUT = 5
# The longest a caller may take to send its whole request, however it trickles it.
READ_DEADLINE = 10
# Connections served at once: each is a thread.
MAX_CONNECTIONS = 16
REVIEW_TIMEOUT = 10
SIGN_TIMEOUT = 15


def admit(status: dict, allowed: str, node: str) -> tuple[str, str]:
    """The pod a TokenReview's status names, as (name, uid), if it may sign here; else ValueError."""
    if not status.get("authenticated"):
        raise ValueError("the token isn't valid")
    if AUDIENCE not in status.get("audiences", []):
        raise ValueError(f"the token isn't for {AUDIENCE}")
    user = status.get("user", {})
    if user.get("username") != allowed:
        raise ValueError(f"{user.get('username')} isn't GAS's session pods' ServiceAccount")
    extra = user.get("extra", {})
    pod, uid, on = (extra.get(k, [None])[0] for k in (POD_NAME, POD_UID, NODE_NAME))
    if not pod or not uid:
        raise ValueError("the token isn't bound to a pod")
    if on != node:
        raise ValueError(f"pod {pod} runs on {on}, not this signer's host, {node}")
    return pod, uid


class Limit:
    """At most `burst` signatures per pod at once, refilled one each `interval` seconds."""

    def __init__(self, interval: float, burst: int) -> None:
        self.interval, self.burst = interval, burst
        self.spent: dict[str, tuple[float, float]] = {}
        self.lock = threading.Lock()

    def take(self, pod: str, now: float) -> bool:
        with self.lock:
            tokens, at = self.spent.get(pod, (float(self.burst), now))
            tokens = min(float(self.burst), tokens + (now - at) / self.interval)
            if tokens < 1:
                self.spent[pod] = (tokens, now)
                return False
            self.spent[pod] = (tokens - 1, now)
            return True


def token_shaped(token: str) -> bool:
    """Whether `token` has a JWT's shape, three base64url parts, as a projected ServiceAccount token does."""
    parts = token.split(".")
    return (
        len(token) <= 8192
        and len(parts) == 3
        and all(p and all(c.isascii() and (c.isalnum() or c in "-_") for c in p) for p in parts)
    )


class Bounded(ThreadingHTTPServer):
    """A ThreadingHTTPServer that serves at most MAX_CONNECTIONS connections at once, closing any past them."""

    def __init__(self, *args: object) -> None:
        super().__init__(*args)
        self.slots = threading.BoundedSemaphore(MAX_CONNECTIONS)

    def process_request(self, request: socket.socket, client_address: object) -> None:
        if not self.slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        super().process_request(request, client_address)

    def process_request_thread(self, request: socket.socket, client_address: object) -> None:
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()


def review(token: str) -> dict:
    """The API server's TokenReview of `token`, for the gas-signer audience."""
    body = {
        "apiVersion": "authentication.k8s.io/v1",
        "kind": "TokenReview",
        "spec": {"token": token, "audiences": [AUDIENCE]},
    }
    host = os.environ["KUBERNETES_SERVICE_HOST"]
    host = f"[{host}]" if ":" in host else host
    request = urllib.request.Request(
        f"https://{host}:{os.environ['KUBERNETES_SERVICE_PORT']}/apis/authentication.k8s.io/v1/tokenreviews",
        data=json.dumps(body).encode(),
        headers={
            "content-type": "application/json",
            "authorization": "Bearer " + (SERVICE_ACCOUNT / "token").read_text().strip(),
        },
        method="POST",
    )
    context = ssl.create_default_context(cafile=str(SERVICE_ACCOUNT / "ca.crt"))
    with urllib.request.urlopen(request, timeout=REVIEW_TIMEOUT, context=context) as answer:
        return json.load(answer).get("status", {})


def requested_digest(body: bytes) -> bytes:
    """The SHA-256 digest a request's JSON body names in hex, as {"digest": "..."}; anything else is refused."""
    match json.loads(body):
        case {"digest": str(hexed)}:
            digest = bytes.fromhex(hexed)
        case _:
            raise ValueError('send {"digest": "<a SHA-256 digest in hex>"}')
    if len(digest) != 32:
        raise ValueError("not a SHA-256 digest")
    return digest


def checked(signature: bytes) -> bytes:
    """`signature`, if it's an ECDSA P-256 signature as tpm2_sign writes one: r and s, 64 bytes, or ASN.1 DER, a
    SEQUENCE of at most 72 bytes; GAS takes either."""
    if len(signature) == 64 or (
        8 <= len(signature) <= 72 and signature[0] == 0x30 and signature[1] == len(signature) - 2
    ):
        return signature
    raise ValueError(f"tpm2_sign wrote {len(signature)} bytes, not an ECDSA P-256 signature")


def sign(digest: bytes, handle: str, auth: str) -> bytes:
    """The TPM's ECDSA P-256 signature of `digest`, as tpm2_sign writes it."""
    with tempfile.TemporaryDirectory() as work:
        digest_file, out = pathlib.Path(work, "digest"), pathlib.Path(work, "sig")
        digest_file.write_bytes(digest)
        subprocess.run(
            [
                "/usr/bin/tpm2_sign",
                "-c",
                handle,
                "-p",
                f"file:{auth}",
                "-g",
                "sha256",
                "-s",
                "ecdsa",
                "-d",
                "-f",
                "plain",
                "-o",
                str(out),
                str(digest_file),
            ],
            check=True,
            capture_output=True,
            timeout=SIGN_TIMEOUT,
        )
        return checked(out.read_bytes())


def handler(args: argparse.Namespace, limit: Limit) -> type[BaseHTTPRequestHandler]:
    reviews = Limit(interval=0.5, burst=20)

    class Handler(BaseHTTPRequestHandler):
        timeout = READ_TIMEOUT

        def setup(self) -> None:
            super().setup()
            # Each read waits at most READ_TIMEOUT; this cuts off a caller trickling a byte at a time.
            self.deadline = threading.Timer(READ_DEADLINE, self.connection.shutdown, (socket.SHUT_RD,))
            self.deadline.start()

        def finish(self) -> None:
            self.deadline.cancel()
            super().finish()

        def answer(self, status: int, body: bytes) -> None:
            self.send_response(status)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self) -> None:
            if self.path != "/sign":
                return self.answer(404, json.dumps({"error": "not found"}).encode())
            # The body is read, bounded, before the token is reviewed, so no caller holds a thread past READ_TIMEOUT.
            length = self.headers.get("content-length")
            if length is None:
                return self.answer(411, json.dumps({"error": "no content-length"}).encode())
            if not length.isdigit():
                return self.answer(400, json.dumps({"error": "an unusable content-length"}).encode())
            if int(length) > 1024:
                return self.answer(413, json.dumps({"error": "a digest's request is under 1 KiB"}).encode())
            body = self.rfile.read(int(length))
            self.deadline.cancel()
            token = self.headers.get("authorization", "").removeprefix("Bearer ").strip()
            # Before asking the API server, which every caller shares: a token no pod could have, and past a few a
            # second, no review.
            if not token_shaped(token):
                return self.answer(401, json.dumps({"error": "send the pod's projected token"}).encode())
            if not reviews.take("all", time.monotonic()):
                return self.answer(429, json.dumps({"error": "the signer reviews a few tokens a second"}).encode())
            try:
                pod, uid = admit(review(token), args.allowed, args.node)
            except (OSError, ValueError) as e:
                print(
                    json.dumps(
                        {
                            "time": time.time(),
                            "pod": None,
                            "digest": None,
                            "result": f"refused: {e}",
                        }
                    ),
                    flush=True,
                )
                return self.answer(403, json.dumps({"error": str(e)}).encode())
            try:
                digest = requested_digest(body)
            except ValueError as e:
                print(
                    json.dumps(
                        {
                            "time": time.time(),
                            "pod": pod,
                            "digest": None,
                            "result": f"refused: {e}",
                        }
                    ),
                    flush=True,
                )
                return self.answer(400, json.dumps({"error": str(e)}).encode())
            if not limit.take(uid, time.monotonic()):
                print(
                    json.dumps(
                        {
                            "time": time.time(),
                            "pod": pod,
                            "digest": digest.hex(),
                            "result": "refused: over its rate",
                        }
                    ),
                    flush=True,
                )
                return self.answer(
                    429,
                    json.dumps({"error": "over this pod's rate of signatures"}).encode(),
                )
            try:
                signature = sign(digest, args.handle, args.auth)
            except (OSError, ValueError, subprocess.SubprocessError) as e:
                print(
                    json.dumps(
                        {
                            "time": time.time(),
                            "pod": pod,
                            "digest": digest.hex(),
                            "result": f"failed: {e}",
                        }
                    ),
                    flush=True,
                )
                return self.answer(500, json.dumps({"error": "the TPM didn't sign"}).encode())
            print(
                json.dumps(
                    {
                        "time": time.time(),
                        "pod": pod,
                        "digest": digest.hex(),
                        "result": "signed",
                    }
                ),
                flush=True,
            )
            self.answer(200, json.dumps({"signature": signature.hex()}).encode())

        def log_message(self, *_: object) -> None:
            pass

    return Handler


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=13500)
    parser.add_argument("--handle", default="0x81010021")
    parser.add_argument("--auth", required=True, help="the key's auth file")
    parser.add_argument(
        "--allowed",
        required=True,
        help="system:serviceaccount:NAMESPACE:NAME of GAS's session pods",
    )
    parser.add_argument("--node", default=os.environ.get("NODE_NAME", ""), help="this host's node name")
    parser.add_argument("--interval", type=float, default=10.0, help="seconds per signature a pod earns")
    parser.add_argument("--burst", type=int, default=3)
    args = parser.parse_args()
    if not args.node:
        parser.error("set --node or NODE_NAME")
    server = Bounded(("", args.port), handler(args, Limit(args.interval, args.burst)))
    server.serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
