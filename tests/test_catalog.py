"""How catalog.py writes a model's measured sizes from the recorded inputs."""

import importlib.util
import json
import pathlib

SCRIPTS = pathlib.Path(__file__).parent.parent / ".github" / "scripts"
SPEC = importlib.util.spec_from_file_location("catalog", SCRIPTS / "catalog.py")
catalog = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(catalog)


def written(record: dict, name: str) -> dict:
    inputs = catalog.Inputs(record, record["measured"], record["cards"])
    entry, _ = catalog.entry(name, record["models"][name], inputs, 4, 1536)
    return entry


def gemma(record: dict) -> dict:
    return written(record, "Gemma-3-4b-it-GGUF")


def test_a_measurement_holds_only_for_every_file_it_was_taken_with() -> None:
    record = json.loads((SCRIPTS / "catalog-inputs.json").read_text())
    assert gemma(record)["computeMiB"] == 122
    files = record["repositories"]["ggml-org/gemma-3-4b-it-GGUF"]
    size, _ = files["mmproj-model-f16.gguf"]
    files["mmproj-model-f16.gguf"] = [size, "0" * 64]
    written = gemma(record)
    for size in ("computeMiB", "computeKiBPerToken", "kvCacheMiBPerSlot"):
        assert size not in written, written


def test_a_chat_model_gets_no_longer_context_than_its_gguf_was_trained_on() -> None:
    record = json.loads((SCRIPTS / "catalog-inputs.json").read_text())
    header = record["headers"][
        "unsloth/Qwen3.6-35B-A3B-GGUF:Qwen3.6-35B-A3B-UD-Q4_K_XL.gguf"
    ]
    assert written(record, "Qwen3.6-35B-A3B-GGUF")["ctxSize"] == 65536
    header["qwen35moe.context_length"] = 32768
    assert written(record, "Qwen3.6-35B-A3B-GGUF")["ctxSize"] == 32768
    header["qwen35moe.context_length"] = 16384
    assert "ctxSize" not in written(record, "Qwen3.6-35B-A3B-GGUF")


def test_a_gguf_checkpoint_without_a_variant_names_its_one_file() -> None:
    record = json.loads((SCRIPTS / "catalog-inputs.json").read_text())
    assert ":" not in record["models"]["bge-reranker-v2-m3-GGUF"]["checkpoint"]
    main = written(record, "bge-reranker-v2-m3-GGUF")["checkpoints"]["main"]
    assert main["checkpoint"] == (
        "pqnet/bge-reranker-v2-m3-Q8_0-GGUF:bge-reranker-v2-m3-q8_0.gguf"
    )
    assert list(main["files"]) == ["bge-reranker-v2-m3-q8_0.gguf"]
