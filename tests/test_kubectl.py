"""kubectl, as the tests run it, says what kubectl said when it fails, with what it read from stdin too."""

import json
import subprocess

import pytest
from conftest import kubectl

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


def test_a_failed_apply_says_what_kubectl_said(tmp_path, monkeypatch):
    config = tmp_path / "kubeconfig"
    config.write_text(json.dumps(NOWHERE))
    monkeypatch.setenv("KUBECONFIG", str(config))
    pod = {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": "p"},
        "spec": {"containers": []},
    }
    with pytest.raises(subprocess.CalledProcessError) as failed:
        kubectl("apply", "-f", "-", stdin=json.dumps(pod))
    said = [
        note for note in failed.value.__notes__ if note.startswith("kubectl said: ")
    ]
    assert said and "127.0.0.1:1" in said[0], failed.value.__notes__
