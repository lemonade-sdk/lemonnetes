"""keyfetch, in a warm agent sandbox: when it asks the gateway again for its key, and how it writes the key."""

import datetime
import http.server
import importlib.util
import json
import pathlib
import ssl
import subprocess
import sys
import threading
import time
from typing import ClassVar

import pytest
from conftest import ROOT

SPEC = importlib.util.spec_from_file_location("keyfetch", ROOT / "deploy" / "gas" / "keyfetch.py")
keyfetch = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(keyfetch)

NOW = datetime.datetime(2026, 12, 30, 12, tzinfo=datetime.UTC).timestamp()


def test_a_key_is_asked_for_again_ten_minutes_before_it_expires() -> None:
    assert not keyfetch.due("2026-12-30T12:50:01Z", NOW)
    assert keyfetch.due("2026-12-30T12:10:00Z", NOW)
    assert keyfetch.wait_after(200, "2026-12-30T12:12:00Z", NOW) == 120


def test_an_unclaimed_pod_asks_again_soon_and_a_busy_gateway_later() -> None:
    assert keyfetch.wait_after(409, None, NOW) == keyfetch.UNCLAIMED_WAIT
    assert keyfetch.wait_after(429, None, NOW) == keyfetch.BUSY_WAIT
    assert keyfetch.wait_after(503, None, NOW) == keyfetch.BUSY_WAIT


def test_a_refused_claim_is_asked_about_again_later_and_a_route_that_isn_t_there_stops_it() -> None:
    assert keyfetch.wait_after(403, None, NOW) == keyfetch.RECHECK
    assert keyfetch.wait_after(404, None, NOW) is None


@pytest.mark.skipif(sys.platform == "win32", reason="keyfetch runs in a Linux pod; Windows has no such file modes")
def test_a_key_replaces_the_last_whole_and_only_its_account_reads_it(tmp_path: pathlib.Path) -> None:
    key = tmp_path / "key"
    keyfetch.write_key(key, "")
    keyfetch.write_key(key, "l8s-" + "a" * 64)
    assert key.read_text() == "l8s-" + "a" * 64
    assert key.stat().st_mode & 0o777 == 0o600
    assert [p.name for p in tmp_path.iterdir()] == ["key"]


def test_it_asks_only_once_a_claim_has_labelled_its_pod(tmp_path: pathlib.Path) -> None:
    labels = tmp_path / "labels"
    labels.write_text('agents.x-k8s.io/warm-pool-sandbox="d33b93d6"\napp.kubernetes.io/component="gas"\n')
    assert not keyfetch.claimed(labels)
    labels.write_text(labels.read_text() + 'l8s.lemonade-server.ai/claimed="true"\n')
    assert keyfetch.claimed(labels)


def test_a_held_key_is_checked_again_every_few_minutes_so_a_new_one_comes_soon_after_a_revocation() -> None:
    assert keyfetch.wait_after(200, "2026-12-30T13:00:00Z", NOW) == keyfetch.RECHECK


def test_gas_trusts_mcp_as_the_gateway_says_for_the_key_unless_screening_is_always(tmp_path: pathlib.Path) -> None:
    trust = tmp_path / "mcp-servers.json"
    for header, screening, trusted in [
        ("true", "whenInternet", True),
        ("false", "whenInternet", False),
        ("true", "always", False),
        (None, "whenInternet", False),
    ]:
        keyfetch.write_trust(trust, header, screening, "http://127.0.0.1:13305/mcp")
        assert json.loads(trust.read_text()) == [
            {"name": "l8s", "url": "http://127.0.0.1:13305/mcp", "trusted": trusted}
        ]


class Gateway(http.server.BaseHTTPRequestHandler):
    """The gateway as a warm pod's keyfetch meets it: /sandbox/key issues a key, and /v1/models drops the connection
    before it answers, as a gateway restarting does."""

    issued: ClassVar[list[str]] = []

    def do_POST(self) -> None:
        Gateway.issued.append(self.path)
        body = json.dumps({"key": "l8s-" + "b" * 64, "expires_at": "2099-01-01T00:00:00Z"}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        self.close_connection = True
        self.connection.close()

    def log_message(self, *_: object) -> None:
        pass


@pytest.mark.skipif(sys.platform == "win32", reason="keyfetch runs in a Linux pod")
def test_a_failed_trust_check_after_a_new_key_keeps_the_key_and_leaves_mcp_untrusted(tmp_path: pathlib.Path) -> None:
    ca, private = tmp_path / "ca.crt", tmp_path / "ca.key"
    subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "1"]
        + ["-subj", "/CN=gateway", "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", private, "-out", ca],
        check=True,
        capture_output=True,
    )
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Gateway)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(ca, private)
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"https://127.0.0.1:{server.server_address[1]}"
    labels, token, key, trust = (tmp_path / name for name in ["labels", "token", "key", "mcp-servers.json"])
    labels.write_text('l8s.lemonade-server.ai/claimed="true"\n')
    token.write_text("a projected token")
    Gateway.issued.clear()
    keyfetch_py = ROOT / "deploy" / "gas" / "keyfetch.py"
    args = [f"--url={url}/sandbox/key", f"--ca={ca}", f"--token={token}", f"--key={key}", f"--labels={labels}"]
    args += [f"--trust={trust}", "--screening=whenInternet", "--mcp-url=http://127.0.0.1:13305/mcp"]
    process = subprocess.Popen([sys.executable, keyfetch_py, *args], stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.monotonic() + 10
        while not trust.exists() and process.poll() is None and time.monotonic() < deadline:
            time.sleep(0.05)
        time.sleep(0.5)
        assert process.poll() is None, process.stderr.read()
        assert key.read_text() == "l8s-" + "b" * 64
        assert json.loads(trust.read_text())[0]["trusted"] is False
        assert Gateway.issued == ["/sandbox/key"], "it asked for another key"
    finally:
        process.kill()
        process.wait()
        server.shutdown()


@pytest.mark.skipif(sys.platform == "win32", reason="keyfetch runs in a Linux pod")
def test_a_failed_trust_check_through_the_sidecar_leaves_mcp_untrusted(tmp_path: pathlib.Path) -> None:
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Gateway)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    trust = tmp_path / "mcp-servers.json"
    # Left trusted by the last check before the container restarted.
    keyfetch.write_trust(trust, "true", "whenInternet", "http://127.0.0.1:13305/mcp")
    keyfetch_py = ROOT / "deploy" / "gas" / "keyfetch.py"
    args = [f"--trust={trust}", "--screening=whenInternet", "--mcp-url=http://127.0.0.1:13305/mcp"]
    args += [f"--models=http://127.0.0.1:{server.server_address[1]}/v1/models"]
    process = subprocess.Popen([sys.executable, keyfetch_py, *args], stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.monotonic() + 10
        while json.loads(trust.read_text())[0]["trusted"] and time.monotonic() < deadline:
            time.sleep(0.05)
        assert json.loads(trust.read_text())[0]["trusted"] is False, "it kept the last check's trust"
    finally:
        process.kill()
        process.wait()
        server.shutdown()
