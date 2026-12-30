"""Lemonade on an install from `l8s install --npu`: an flm model runs on the NPU and answers."""

import json

import pytest
from cluster import Lemonade, kubectl

NPU = "devic.es/npu"


@pytest.fixture(scope="module")
def npu_model(pytestconfig: pytest.Config) -> str:
    name = pytestconfig.getoption("--npu-model")
    if name is None:
        pytest.skip("run with --npu-model, an flm model the install declares")
    nodes = json.loads(kubectl("get", "nodes", "-o", "json"))["items"]
    if not any(int(node["status"].get("allocatable", {}).get(NPU, "0")) for node in nodes):
        pytest.skip(f"no Node offers {NPU}")
    return name


@pytest.mark.npu
# FastFlowLM's own download as the model loads, then its first answer.
@pytest.mark.timeout(2400, method="thread")
def test_an_flm_model_runs_on_the_npu_and_answers(lemonade: Lemonade, npu_model: str) -> None:
    status, body, _ = lemonade.call("load", {"model_name": npu_model}, timeout=1800)
    assert status == 200, body
    status, health, _ = lemonade.call("health")
    assert status == 200, health
    entries = [m for m in health["all_models_loaded"] if m["model_name"] == npu_model]
    assert entries and entries[0]["device"] == "npu", health
    status, chat, _ = lemonade.call(
        "chat/completions",
        {
            "model": npu_model,
            "messages": [
                {
                    "role": "user",
                    "content": "What is 7 times 6? Answer with the number only.",
                }
            ],
            "temperature": 0,
            "max_tokens": 32,
            "enable_thinking": False,
        },
        timeout=600,
    )
    assert status == 200, chat
    assert "42" in chat["choices"][0]["message"]["content"], chat
