"""The chart's own gateway certificate, as apps trust it: a CA that signs it, whose key no Secret keeps."""

import base64
import re
import ssl
import subprocess
import tempfile
from pathlib import Path

from cluster import CHART

SERVICE = "lemonade.lemonade.svc"


def secrets() -> dict[str, dict[str, bytes]]:
    """Each Secret's decoded data, by name, as Helm renders the chart with no cluster to read."""
    chart = subprocess.run(
        ["helm", "template", "lemonade", str(CHART), "--namespace", "lemonade"]
        + ["-f", str(CHART / "tests/hosts-values.yaml"), "--set", "renderWithoutCluster=true"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    found = {}
    for document in chart.split("\n---\n"):
        if re.search(r"^kind: Secret$", document, re.MULTILINE) and "\ndata:\n" in document:
            name = re.search(r"^  name: (\S+)$", document, re.MULTILINE).group(1)
            data = document.split("\ndata:\n", 1)[1]
            found[name] = {k: base64.b64decode(v) for k, v in re.findall(r"^  (\S+): (\S+)$", data, re.MULTILINE)}
    return found


def trusting(pem: bytes) -> ssl.SSLContext:
    """A client context that trusts only `pem`."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(cadata=pem.decode())
    return context


def test_apps_trust_a_ca_which_python_and_truststore_read_as_one():
    tls = secrets()["lemonade-gateway-tls"]
    # truststore, which GAIA and pip use on Windows, takes a CA file only through get_ca_certs, which lists CAs alone.
    assert len(trusting(tls["ca.crt"]).get_ca_certs(binary_form=True)) == 1
    assert trusting(tls["tls.crt"]).cert_store_stats()["x509_ca"] == 0


def test_a_client_trusting_the_ca_alone_verifies_the_gateways_certificate_at_its_service_name():
    tls = secrets()["lemonade-gateway-tls"]
    server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    with tempfile.TemporaryDirectory() as folder:
        cert, key = Path(folder, "tls.crt"), Path(folder, "tls.key")
        cert.write_bytes(tls["tls.crt"])
        key.write_bytes(tls["tls.key"])
        server.load_cert_chain(cert, key)
    to_server, to_client = ssl.MemoryBIO(), ssl.MemoryBIO()
    from_client, from_server = ssl.MemoryBIO(), ssl.MemoryBIO()
    client = trusting(tls["ca.crt"]).wrap_bio(to_client, to_server, server_hostname=SERVICE)
    served = server.wrap_bio(from_client, from_server, server_side=True)
    done = {client: False, served: False}
    for _ in range(10):
        for end in done:
            try:
                end.do_handshake()
                done[end] = True
            except ssl.SSLWantReadError:
                pass
        from_client.write(to_server.read())
        to_client.write(from_server.read())
    assert all(done.values())


def test_no_secret_keeps_a_private_key_but_the_gateways_own():
    found = secrets()
    keys = [value for data in found.values() for value in data.values() if b"PRIVATE KEY" in value]
    assert keys == [found["lemonade-gateway-tls"]["tls.key"]]
