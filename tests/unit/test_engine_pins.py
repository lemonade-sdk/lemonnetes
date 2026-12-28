"""The slim Lemonade image refuses an engine build whose bytes differ from engine-pins.json's pin.

Lemonade, in the image L8S_LEMONADE_IMAGE names, installs llama.cpp's CPU build through an HTTPS proxy this test runs,
which answers for github.com and api.github.com with a certificate of the test's own authority, as a replaced
release would: the build's bytes and GitHub's digest change together. The real build, fetched from GitHub first,
installs through the same proxy, so the refusal is the pin's.
"""

import hashlib
import http.server
import json
import os
import pathlib
import socketserver
import ssl
import subprocess
import threading
import time
import urllib.request

import pytest

IMAGE = os.environ.get("L8S_LEMONADE_IMAGE", "")
REPO = "ggml-org/llama.cpp"
pytestmark = pytest.mark.skipif(
    not IMAGE, reason="set L8S_LEMONADE_IMAGE to a slim Lemonade image"
)


def docker(*args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["docker", *args], capture_output=True, text=True, check=check
    )


class Release(http.server.BaseHTTPRequestHandler):
    """GitHub's release download and its API listing, for one asset, from `self.server.asset`."""

    def do_GET(self) -> None:
        name, body = self.server.asset
        host = self.headers.get("Host", "").split(":")[0]
        if host == "github.com" and self.path.endswith(f"/{name}"):
            kind = "application/octet-stream"
        elif host == "api.github.com" and self.path.startswith(
            f"/repos/{REPO}/releases/tags/"
        ):
            digest = "sha256:" + hashlib.sha256(body).hexdigest()
            body = json.dumps({"assets": [{"name": name, "digest": digest}]}).encode()
            kind = "application/json"
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_: object) -> None:
        pass


class Proxy(socketserver.ThreadingTCPServer):
    """An HTTP CONNECT proxy that answers each tunnel itself, over TLS, with `Release`."""

    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address: tuple[str, int], tls: ssl.SSLContext) -> None:
        self.tls = tls
        self.asset: tuple[str, bytes] = ("", b"")
        super().__init__(address, Tunnel)


class Tunnel(socketserver.StreamRequestHandler):
    def handle(self) -> None:
        if not self.rfile.readline().startswith(b"CONNECT "):
            return
        while self.rfile.readline() not in (b"\r\n", b"\n", b""):
            pass
        self.connection.sendall(b"HTTP/1.1 200 Connection established\r\n\r\n")
        try:
            inner = self.server.tls.wrap_socket(self.connection, server_side=True)
        except (ssl.SSLError, OSError):
            return
        Release(inner, self.client_address, self.server)


@pytest.fixture(scope="module")
def authority(
    tmp_path_factory: pytest.TempPathFactory,
) -> tuple[ssl.SSLContext, pathlib.Path]:
    """A test certificate authority, its certificate for GitHub's hosts, and a CA bundle that trusts it."""
    folder = tmp_path_factory.mktemp("authority")

    def openssl(*args: str) -> None:
        subprocess.run(["openssl", *args], cwd=folder, check=True, capture_output=True)

    openssl(
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "1",
        "-subj",
        "/CN=l8s test authority",
        "-keyout",
        "ca.key",
        "-out",
        "ca.crt",
    )
    openssl(
        "req",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=github.com",
        "-keyout",
        "host.key",
        "-out",
        "host.csr",
    )
    (folder / "san.ext").write_text(
        "subjectAltName=DNS:github.com,DNS:api.github.com\n"
    )
    openssl(
        "x509",
        "-req",
        "-in",
        "host.csr",
        "-CA",
        "ca.crt",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        "san.ext",
        "-out",
        "host.crt",
    )
    tls = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH)
    tls.load_cert_chain(folder / "host.crt", folder / "host.key")
    bundle = folder / "bundle.crt"
    bundle.write_bytes((folder / "ca.crt").read_bytes())
    return tls, bundle


@pytest.fixture(scope="module")
def proxy(authority: tuple[ssl.SSLContext, pathlib.Path]) -> Proxy:
    gateway = docker(
        "network",
        "inspect",
        "bridge",
        "-f",
        "{{range .IPAM.Config}}{{.Gateway}}{{end}}",
    ).stdout.strip()
    server = Proxy((gateway, 0), authority[0])
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield server
    server.shutdown()
    server.server_close()


@pytest.fixture(scope="module")
def build() -> tuple[str, bytes, str | None]:
    """llama.cpp's CPU build for x86-64, as the image's Lemonade names it, from GitHub, and the image's pin of it."""
    versions = json.loads(
        docker(
            "run",
            "--rm",
            "--entrypoint",
            "cat",
            IMAGE,
            "/opt/lemonade/resources/backend_versions.json",
        ).stdout
    )
    tag = versions["llamacpp"]["cpu"]
    name = f"llama-{tag}-bin-ubuntu-x64.tar.gz"
    with urllib.request.urlopen(
        f"https://github.com/{REPO}/releases/download/{tag}/{name}", timeout=300
    ) as answer:
        body = answer.read()
    return (
        name,
        body,
        versions["checksums"].get("github", {}).get(REPO, {}).get(tag, {}).get(name),
    )


def install(
    proxy: Proxy, bundle: pathlib.Path, served: bytes, name: str
) -> tuple[subprocess.CompletedProcess, str, str]:
    """Installs llamacpp:cpu in a fresh Lemonade, served `served`; returns the install, the files the build left, and
    Lemonade's log."""
    proxy.asset = (name, served)
    host, port = proxy.server_address
    started = docker(
        "run",
        "-d",
        "--rm",
        "--add-host",
        f"proxy:{host}",
        "-e",
        f"HTTPS_PROXY=http://proxy:{port}",
        "-v",
        f"{bundle}:/etc/ssl/certs/ca-certificates.crt:ro",
        IMAGE,
        "./lemond",
        "--host",
        "127.0.0.1",
        "--no-broadcast",
    )
    container = started.stdout.strip()
    try:
        deadline = time.monotonic() + 60
        while docker(
            "exec",
            container,
            "curl",
            "-sf",
            "-o",
            "/dev/null",
            "http://127.0.0.1:13305/live",
            check=False,
        ).returncode:
            assert time.monotonic() < deadline, docker(
                "logs", container, check=False
            ).stderr
            time.sleep(1)
        installed = docker(
            "exec",
            container,
            "./lemonade",
            "backends",
            "install",
            "llamacpp:cpu",
            check=False,
        )
        listed = docker(
            "exec",
            container,
            "find",
            "/opt/lemonade/.cache/lemonade/bin",
            "-name",
            "llama-server",
        )
        logs = docker("logs", container, check=False)
        return installed, listed.stdout, logs.stdout + logs.stderr
    finally:
        docker("rm", "-f", container, check=False)


def test_a_build_whose_bytes_and_published_digest_both_changed_is_refused(
    proxy, authority, build
):
    name, body, _ = build
    tampered = body + b"\0"
    installed, left, log = install(proxy, authority[1], tampered, name)
    assert installed.returncode != 0, installed.stdout + installed.stderr + log
    assert not left, left
    assert (
        hashlib.sha256(tampered).hexdigest()
        in installed.stdout + installed.stderr + log
    )


def test_the_pinned_build_installs_through_the_same_proxy(proxy, authority, build):
    name, body, pin = build
    assert pin == "sha256:" + hashlib.sha256(body).hexdigest()
    installed, left, log = install(proxy, authority[1], body, name)
    assert installed.returncode == 0, installed.stdout + installed.stderr + log
    assert left.strip().endswith("llama-server"), log
