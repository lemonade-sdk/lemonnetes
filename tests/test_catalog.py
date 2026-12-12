"""How catalog.py writes a model's measured sizes from the recorded inputs."""

import importlib.util
import json
import pathlib

SCRIPTS = pathlib.Path(__file__).parent.parent / ".github" / "scripts"
SPEC = importlib.util.spec_from_file_location("catalog", SCRIPTS / "catalog.py")
catalog = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(catalog)


def gemma(record: dict) -> dict:
    inputs = catalog.Inputs(record, record["measured"], record["cards"])
    written, _ = catalog.entry(
        "Gemma-3-4b-it-GGUF", record["models"]["Gemma-3-4b-it-GGUF"], inputs, 4, 1536
    )
    return written


def test_a_measurement_holds_only_for_every_file_it_was_taken_with() -> None:
    record = json.loads((SCRIPTS / "catalog-inputs.json").read_text())
    assert gemma(record)["computeMiB"] == 122
    files = record["repositories"]["ggml-org/gemma-3-4b-it-GGUF"]
    size, _ = files["mmproj-model-f16.gguf"]
    files["mmproj-model-f16.gguf"] = [size, "0" * 64]
    written = gemma(record)
    for size in ("computeMiB", "computeKiBPerToken", "kvCacheMiBPerSlot"):
        assert size not in written, written
