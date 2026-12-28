"""deploy/coder/demo.sh's checks before it changes a cluster."""

import json
import pathlib
import subprocess

import pytest
from test_kubectl import NOWHERE
from test_redact import BASH

DEMO = pathlib.Path(__file__).parent.parent / "deploy" / "coder" / "demo.sh"
pytestmark = pytest.mark.skipif(
    BASH is None,
    reason="no bash but WSL's on PATH; CI's steps run the script with Git's",
)


def test_an_unreachable_cluster_stops_the_demo_before_it_changes_anything(
    tmp_path, monkeypatch
):
    config = tmp_path / "kubeconfig"
    config.write_text(json.dumps(NOWHERE))
    monkeypatch.setenv("KUBECONFIG", str(config))
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    (workspace / "Dockerfile").write_text("FROM scratch\n")
    (workspace / "check.sh").write_text("")
    ran = subprocess.run(
        [BASH, str(DEMO), "--distribution", "kind", "--workspace", str(workspace)],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert ran.returncode == 2, ran.stderr
    assert (
        "Helm couldn't tell whether release lemonade in namespace lemonade is there"
        in ran.stderr
    ), ran.stderr
    assert "127.0.0.1:1" in ran.stderr, ran.stderr
    assert not (tmp_path / ".demo").exists()


def test_an_earlier_demos_exposure_file_stops_the_demo_until_removed(
    tmp_path, monkeypatch
):
    config = tmp_path / "kubeconfig"
    config.write_text(json.dumps(NOWHERE))
    monkeypatch.setenv("KUBECONFIG", str(config))
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    (workspace / "Dockerfile").write_text("FROM scratch\n")
    (workspace / "check.sh").write_text("")
    (tmp_path / ".demo").mkdir()
    (tmp_path / ".demo" / "key-exposed").write_text("")
    ran = subprocess.run(
        [BASH, str(DEMO), "--distribution", "kind", "--workspace", str(workspace)],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert ran.returncode == 2, ran.stderr
    assert ".demo/key-exposed" in ran.stderr, ran.stderr
    assert "l8s key rotate --secret agents/<name>" in ran.stderr, ran.stderr
    assert (tmp_path / ".demo" / "key-exposed").exists()
