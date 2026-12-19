"""How measure-compute.py reads a model's files and llama-server arguments, before it starts llama.cpp."""

import hashlib
import importlib.util
import pathlib
import re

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
    ("text", "given"),
    [
        ('"-ub" 2048 -b  4096', {"-ub": ["2048"], "-b": ["4096"]}),
        ("--batch_size 4096 -cram 0", {"--batch-size": ["4096"], "-cram": ["0"]}),
        (
            "--ubatch-size=1024 -ub 256 -ub 512",
            {"--ubatch-size": ["1024"], "-ub": ["512"]},
        ),
        (
            "--temp -0.5 --logit-bias 15043 -1",
            {"--temp": ["-0.5"], "--logit-bias": ["15043", "-1"]},
        ),
    ],
)
def test_each_flag_keeps_its_last_values_as_lemonade_maps_them(
    text: str, given: dict[str, list[str]]
) -> None:
    assert measure_compute.flags(measure_compute.custom_args(text)) == given


def test_the_batch_is_llama_cpp_s_own_after_it_caps_it() -> None:
    line = "[4096] 0.11.666.656 I llama_context: n_ubatch              = 2048\n"
    assert measure_compute.UBATCH.search(line).group(1) == "2048"


@pytest.mark.parametrize(
    ("model", "reason"),
    [
        ({"checkpoints": {"main": {}, "draft": {}}}, "a draft model"),
        ({"checkpoints": {"main": {}}, "labels": ["chat", "mtp"]}, "the mtp label"),
        ({"checkpoints": {"main": {}}, "labels": ["dflash"]}, "the dflash label"),
        ({"checkpoints": {"main": {}, "mmproj": {}}, "labels": ["vision"]}, None),
    ],
)
def test_a_model_lemonade_decodes_speculatively_is_refused(
    model: dict, reason: str | None
) -> None:
    assert measure_compute.speculative(model) == reason


def test_a_flag_s_value_goes_apart_since_llama_server_reads_no_equals() -> None:
    tokens = measure_compute.custom_args(
        "--ubatch-size=1024 --override-kv a=str:b --temp -0.5"
    )
    assert measure_compute.launched(tokens) == [
        "--ubatch-size",
        "1024",
        "--override-kv",
        "a=str:b",
        "--temp",
        "-0.5",
    ]


def test_lemonade_s_tag_is_the_chart_s_lemonade_image_s() -> None:
    assert re.fullmatch(r"v[\d.]+", measure_compute.lemonade_tag())
