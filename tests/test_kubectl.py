"""kubectl, as the tests run it, says what kubectl said when it fails, with what it read from stdin too."""

import json
import subprocess

import pytest
from conftest import NOWHERE, kubectl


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
