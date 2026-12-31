"""The GAS signer and the tpm2_sign GAS's session pods run in its place: what each takes and what each refuses."""

import importlib.machinery
import importlib.util
import pathlib
import socket
import subprocess
import sys
import time

import pytest
from conftest import ROOT

GAS = ROOT / "deploy" / "gas"
SPEC = importlib.util.spec_from_file_location("signer", GAS / "signer.py")
signer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(signer)
STAND_IN = importlib.util.spec_from_loader(
    "tpm2_sign",
    importlib.machinery.SourceFileLoader("tpm2_sign", str(GAS / "tpm2_sign")),
)
tpm2_sign = importlib.util.module_from_spec(STAND_IN)
STAND_IN.loader.exec_module(tpm2_sign)

# What GAS's ledger signer runs (GAS: stack/shared/ledger_signer.js).
GAS_ARGV = [
    "-c", "0x81010021", "-p", "file:/etc/gas/ledger-key.auth", "-g", "sha256", "-s", "ecdsa", "-d", "-f", "plain",
    "-o", "/tmp/sig.bin", "/tmp/digest.bin",
]  # fmt: skip
SESSIONS = "system:serviceaccount:lemonade:lemonade-gas-session"


def review(**user: object) -> dict:
    extra = {
        signer.POD_NAME: ["lemonade-gas-alice-7d9f"],
        signer.POD_UID: ["0b1c"],
        signer.NODE_NAME: ["host-1"],
    }
    return {
        "authenticated": True,
        "audiences": [signer.AUDIENCE],
        "user": {"username": SESSIONS, "extra": extra} | user,
    }


def test_the_stand_in_takes_what_gas_runs() -> None:
    args = tpm2_sign.parse(GAS_ARGV)
    assert (args.handle, args.hash, args.scheme, args.format) == (
        "0x81010021",
        "sha256",
        "ecdsa",
        "plain",
    )
    assert args.out == pathlib.Path("/tmp/sig.bin")
    assert args.digest == pathlib.Path("/tmp/digest.bin")


@pytest.mark.parametrize(
    "change",
    [
        lambda a: [x for x in a if x != "-d"],
        lambda a: [("sha384" if x == "sha256" else x) for x in a],
        lambda a: [("rsassa" if x == "ecdsa" else x) for x in a],
        lambda a: [("tss" if x == "plain" else x) for x in a],
        lambda a: a + ["--extra"],
    ],
    ids=[
        "a message, not a digest",
        "another hash",
        "another scheme",
        "another format",
        "anything else",
    ],
)
def test_the_stand_in_refuses_any_other_use(change) -> None:
    with pytest.raises(SystemExit):
        tpm2_sign.parse(change(GAS_ARGV))


def test_the_stand_in_sends_only_a_sha256_digest(tmp_path: pathlib.Path) -> None:
    (tmp_path / "d").write_bytes(b"\1" * 32)
    assert tpm2_sign.read_digest(tmp_path / "d") == b"\1" * 32
    (tmp_path / "m").write_bytes(b"a checkpoint's bytes, not its digest")
    with pytest.raises(ValueError, match="not a SHA-256 digest"):
        tpm2_sign.read_digest(tmp_path / "m")


@pytest.mark.parametrize(
    "body",
    [
        b"[]",
        b'"digest"',
        b'{"digest": 1}',
        b'{"digest": null}',
        b'{"digest": "zz"}',
        b'{"digest": "00"}',
        b"\xff",
        b"{}",
    ],
)
def test_the_signer_refuses_any_malformed_request_as_a_bad_request(body: bytes) -> None:
    with pytest.raises(ValueError):
        signer.requested_digest(body)


def test_the_signer_reads_a_digest_in_hex() -> None:
    assert signer.requested_digest(b'{"digest": "' + b"ab" * 32 + b'"}') == bytes.fromhex("ab" * 32)


def test_the_stand_in_writes_only_a_p256_signature() -> None:
    assert tpm2_sign.signature_of({"signature": "ab" * 64}) == b"\xab" * 64
    with pytest.raises(ValueError, match="not an ECDSA P-256 signature"):
        tpm2_sign.signature_of({"signature": "ab" * 70})


def test_the_signer_admits_a_session_pod_on_its_host() -> None:
    assert signer.admit(review(), SESSIONS, "host-1") == (
        "lemonade-gas-alice-7d9f",
        "0b1c",
    )


@pytest.mark.parametrize(
    ("status", "why"),
    [
        (review() | {"authenticated": False}, "isn't valid"),
        (
            review() | {"audiences": ["https://kubernetes.default.svc"]},
            "isn't for gas-signer",
        ),
        (
            review(username="system:serviceaccount:lemonade:default"),
            "isn't GAS's session pods'",
        ),
        (review(extra={}), "isn't bound to a pod"),
    ],
    ids=[
        "an invalid token",
        "another audience",
        "another ServiceAccount",
        "a token not bound to a pod",
    ],
)
def test_the_signer_refuses_anyone_else(status: dict, why: str) -> None:
    with pytest.raises(ValueError, match=why):
        signer.admit(status, SESSIONS, "host-1")


def test_the_signer_refuses_a_session_pod_on_another_host() -> None:
    with pytest.raises(ValueError, match="not this signer's host"):
        signer.admit(review(), SESSIONS, "host-2")


def test_a_pod_signs_its_burst_then_one_per_interval() -> None:
    limit = signer.Limit(interval=10, burst=3)
    assert [limit.take("pod", 0) for _ in range(4)] == [True, True, True, False]
    assert not limit.take("pod", 5)
    assert limit.take("pod", 10)
    assert limit.take("another pod", 10)


@pytest.fixture(scope="module")
def server() -> tuple[str, int]:
    """The signer itself, on a free local port, with no API server, so any request reaching its TokenReview fails."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    argv = [
        sys.executable,
        str(GAS / "signer.py"),
        "--port",
        str(port),
        "--auth",
        "/nonexistent",
        "--allowed",
        SESSIONS,
    ]
    process = subprocess.Popen([*argv, "--node", "host-1"], stdout=subprocess.DEVNULL)
    deadline = time.monotonic() + 10
    while True:
        try:
            socket.create_connection(("127.0.0.1", port), timeout=1).close()
            break
        except OSError:
            assert time.monotonic() < deadline, "the signer didn't listen"
            time.sleep(0.1)
    yield "127.0.0.1", port
    process.terminate()
    process.wait()


def exchange(server: tuple[str, int], request: bytes) -> tuple[bytes, float]:
    """What the signer answers `request`, and in how many seconds, once it answers or closes."""
    start = time.monotonic()
    with socket.create_connection(server, timeout=signer.READ_TIMEOUT + 5) as conn:
        conn.sendall(request)
        answer = b""
        while chunk := conn.recv(4096):
            answer += chunk
    return answer, time.monotonic() - start


@pytest.mark.parametrize(
    ("length", "status"),
    [(None, b"411"), ("-1", b"400"), ("ten", b"400"), ("1025", b"413")],
)
def test_the_signer_refuses_a_missing_or_unusable_length_before_reading_or_reviewing(
    server: tuple[str, int], length: str | None, status: bytes
) -> None:
    header = f"content-length: {length}\r\n" if length is not None else ""
    request = f"POST /sign HTTP/1.1\r\nhost: signer\r\nauthorization: Bearer t\r\n{header}\r\n".encode()
    answer, _ = exchange(server, request)
    assert answer.startswith(b"HTTP/1.0 " + status), answer


def test_the_signer_drops_a_caller_that_withholds_its_body(server: tuple[str, int]) -> None:
    request = b"POST /sign HTTP/1.1\r\nhost: signer\r\ncontent-length: 80\r\n\r\n"
    _, seconds = exchange(server, request)
    assert seconds < signer.READ_TIMEOUT + 2


def test_the_signer_drops_a_caller_that_withholds_its_headers(server: tuple[str, int]) -> None:
    _, seconds = exchange(server, b"POST /sign HTTP/1.1\r\nhost: sig")
    assert seconds < signer.READ_TIMEOUT + 2


def test_the_stand_in_waits_as_long_as_the_signer_may_take() -> None:
    assert tpm2_sign.TIMEOUT > signer.READ_TIMEOUT + signer.REVIEW_TIMEOUT + signer.SIGN_TIMEOUT


def test_the_signer_drops_a_caller_that_trickles_its_request(server: tuple[str, int]) -> None:
    start = time.monotonic()
    with socket.create_connection(server, timeout=signer.READ_DEADLINE + 10) as conn:
        conn.sendall(b"POST /sign HTTP/1.1\r\nhost: signer\r\n")
        try:
            while time.monotonic() - start < signer.READ_DEADLINE + 5:
                conn.sendall(b"x")
                time.sleep(signer.READ_TIMEOUT / 2)
                conn.settimeout(0.01)
                try:
                    if conn.recv(4096) == b"":
                        break
                except TimeoutError:
                    pass
        except (BrokenPipeError, ConnectionResetError):
            pass
    assert time.monotonic() - start < signer.READ_DEADLINE + 3


# A TPM's ECDSA P-256 signature as tpm2_sign -f plain may write it, ASN.1 DER, 70 bytes here.
DER = bytes([0x30, 0x44, 0x02, 0x20]) + b"\x11" * 32 + bytes([0x02, 0x20]) + b"\x22" * 32


def test_the_signer_and_its_stand_in_take_a_der_signature_or_a_64_byte_one() -> None:
    assert signer.checked(DER) == DER
    assert signer.checked(b"\xab" * 64) == b"\xab" * 64
    assert tpm2_sign.signature_of({"signature": DER.hex()}) == DER
    for bad in (b"", b"\x30" * 80, b"\x31" + DER[1:]):
        with pytest.raises(ValueError):
            signer.checked(bad)


def test_the_signer_refuses_a_token_no_pod_could_have_without_reviewing_it(server: tuple[str, int]) -> None:
    body = b'{"digest": "' + b"00" * 32 + b'"}'
    request = b"POST /sign HTTP/1.1\r\nhost: signer\r\nauthorization: Bearer not-a-token\r\n"
    answer, _ = exchange(server, request + f"content-length: {len(body)}\r\n\r\n".encode() + body)
    assert answer.startswith(b"HTTP/1.0 401"), answer


def test_the_signer_serves_a_bounded_number_of_connections_at_once(server: tuple[str, int]) -> None:
    held = [socket.create_connection(server, timeout=5) for _ in range(signer.MAX_CONNECTIONS)]
    try:
        with socket.create_connection(server, timeout=2) as extra:
            assert extra.recv(1) == b""
    finally:
        for conn in held:
            conn.close()
