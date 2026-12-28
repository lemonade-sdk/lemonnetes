"""deploy/coder/demo.sh's checks before it changes a cluster."""

import json
import subprocess

from conftest import BASH, NEEDS_BASH, ROOT

DEMO = ROOT / "deploy" / "coder" / "demo.sh"
pytestmark = NEEDS_BASH
# A cluster that nothing serves, so kubectl fails at once, saying why.
NOWHERE = {
    "apiVersion": "v1",
    "kind": "Config",
    "clusters": [{"name": "nowhere", "cluster": {"server": "https://127.0.0.1:1"}}],
    "users": [{"name": "nobody", "user": {"token": "nobody"}}],
    "contexts": [
        {"name": "nowhere", "context": {"cluster": "nowhere", "user": "nobody"}}
    ],
    "current-context": "nowhere",
}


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
