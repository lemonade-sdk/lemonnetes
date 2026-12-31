"""keyfetch, in a warm agent sandbox: when it asks the gateway again for its key, and how it writes the key."""

import datetime
import importlib.util
import json
import pathlib
import sys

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
