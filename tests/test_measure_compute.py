"""How measure-compute.py reads a model's files and llama-server arguments, before it starts llama.cpp."""

import hashlib
import importlib.util
import pathlib

import pytest

SCRIPT = (
    pathlib.Path(__file__).parent.parent / ".github" / "scripts" / "measure-compute.py"
)
SPEC = importlib.util.spec_from_file_location("measure_compute", SCRIPT)
measure_compute = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(measure_compute)


def test_a_split_model_loads_from_its_first_shard_and_counts_every_shard(
    tmp_path: pathlib.Path,
) -> None:
    repo = "unsloth/Qwen3.5-122B-A10B-GGUF"
    shards = [
        f"UD-Q4_K_XL/Qwen3.5-122B-A10B-UD-Q4_K_XL-0000{n}-of-00003.gguf"
        for n in (1, 2, 3)
    ]
    pins = {}
    for size, shard in enumerate(shards, start=1):
        path = tmp_path / repo / shard
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"\0" * size)
        pins[shard] = hashlib.sha256(path.read_bytes()).hexdigest()
    model = {
        "checkpoints": {"main": {"checkpoint": f"{repo}:UD-Q4_K_XL", "files": pins}}
    }
    paths = measure_compute.files(model, tmp_path)
    assert paths["main"] == [tmp_path / repo / shard for shard in shards]
    assert sum(path.stat().st_size for path in paths["main"]) == 6


@pytest.mark.parametrize(
    ("text", "tokens"),
    [
        ('"-ub" 2048', ["-ub", "2048"]),
        ("-ub  2048 -b   4096", ["-ub", "2048", "-b", "4096"]),
        (
            "--override-kv 'a=str:b c' -fa \"off\"",
            ["--override-kv", "a=str:b c", "-fa", "off"],
        ),
    ],
)
def test_arguments_split_as_lemonade_splits_them(text: str, tokens: list[str]) -> None:
    assert measure_compute.custom_args(text) == tokens


@pytest.mark.parametrize(
    ("text", "ubatch"),
    [
        ('"-ub" 2048', 2048),
        ("-ub  2048", 2048),
        ("--ubatch-size=1024 -b 256", 256),
        ("-b '4096'", 512),
        ("--temp 0.6 --top-p 0.95", None),
        ("--logit-bias 15043-1 -ub 1024", 1024),
    ],
)
def test_the_batch_comes_from_the_model_s_own_arguments(
    text: str, ubatch: int | None
) -> None:
    assert measure_compute.own_ubatch(measure_compute.custom_args(text)) == ubatch
