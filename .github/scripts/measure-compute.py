"""Measures a llama.cpp model's compute buffer and fixed KV cache on the CPU, for its catalog sizes.

Runs the llama-server build Lemonade pins at the chart's Lemonade image, with the arguments the chart
gives an engine, at two contexts, and reads llama.cpp's own sched_reserve line. With flash attention,
the compute buffer is n_ubatch x (computeKiBPerToken + 2 B per token of context, the mask), so the two
contexts must agree on computeKiBPerToken. The KV cache that grows with the context gives
kvCacheKiBPerToken, where the model doesn't set it, and the rest, such as sliding-window layers', is
fixed per slot, as are a hybrid model's recurrent state and the output buffer: kvCacheMiBPerSlot. A
vision model's projector has a compute buffer of its own, fixed per engine: computeMiB. It prints the
fields for a models entry, with weightsMiB from the files where the model doesn't set it. It also
prints how far each engine process's anonymous memory and mapped weights, once loaded, exceed its
weightsMiB, KV cache, recurrent state, and output and compute buffers, which the chart counts per
engine; the chart's per-engine 27 MiB must cover these.
Downloads go to --cache, each file checked against its pin.
"""

import argparse
import hashlib
import json
import math
import os
import pathlib
import re
import socket
import subprocess
import tarfile
import time
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[2]
CHART = ROOT / "deploy" / "chart" / "lemonnetes"
VERSIONS = "https://raw.githubusercontent.com/lemonade-sdk/lemonade/{tag}/src/cpp/resources/backend_versions.json"
RELEASE = "https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/{build}"
ASSET = "llama-{build}-bin-ubuntu-x64.tar.gz"
FILE = "https://huggingface.co/{repo}/resolve/main/{path}"
# A token Lemonade's build_custom_args_map reads as a negative number, not a flag.
NUMBER = re.compile(r"-(\d+(\.\d*)?|\.\d+)([eE][-+]?\d+)?")
COMPUTE = re.compile(r"sched_reserve:\s+CPU compute buffer size =\s+([\d.]+) MiB")
KV = re.compile(r"llama_kv_cache:\s+CPU KV buffer size =\s+([\d.]+) MiB")
RECURRENT = re.compile(r"llama_memory_recurrent:\s+CPU RS buffer size =\s+([\d.]+) MiB")
OUTPUT = re.compile(r"llama_context:\s+CPU\s+output buffer size =\s+([\d.]+) MiB")
PROJECTOR = re.compile(r"mtmd_context:\s+CPU compute buffer size =\s+([\d.]+) MiB")
REPACK = re.compile(r"load_tensors:\s+CPU_REPACK model buffer size =\s+([\d.]+) MiB")
MAPPED = re.compile(r"load_tensors:\s+CPU_Mapped model buffer size =\s+([\d.]+) MiB")
LOADED = re.compile(r"server_run_i: model loaded|listening on")
UBATCH = re.compile(r"llama_context: n_ubatch\s+=\s+(\d+)")


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def download(url: str, path: pathlib.Path, pin: str) -> pathlib.Path:
    if not path.exists() or sha256(path) != pin:
        path.parent.mkdir(parents=True, exist_ok=True)
        partial = path.with_suffix(path.suffix + ".part")
        urllib.request.urlretrieve(url, partial)
        if sha256(partial) != pin:
            partial.unlink()
            raise SystemExit(f"{url} doesn't match its pin {pin}")
        partial.rename(path)
    return path


def lemonade_tag() -> str:
    values = (CHART / "values.yaml").read_text(encoding="utf-8")
    return re.search(r"^image: \S+:(v[\d.]+)@", values, re.MULTILINE).group(1)


def llama_server(cache: pathlib.Path) -> tuple[pathlib.Path, str]:
    with urllib.request.urlopen(VERSIONS.format(tag=lemonade_tag())) as answer:
        build = json.load(answer)["llamacpp"]["cpu"]
    binary = cache / f"llama-{build}" / "llama-server"
    if binary.exists():
        return binary, build
    # GitHub's API limits anonymous callers per address; CI passes its token.
    headers = (
        {"Authorization": f"Bearer {os.environ['GITHUB_TOKEN']}"}
        if "GITHUB_TOKEN" in os.environ
        else {}
    )
    with urllib.request.urlopen(
        urllib.request.Request(RELEASE.format(build=build), headers=headers)
    ) as answer:
        assets = {
            asset["name"]: asset["digest"] for asset in json.load(answer)["assets"]
        }
    name = ASSET.format(build=build)
    archive = download(
        f"https://github.com/ggml-org/llama.cpp/releases/download/{build}/{name}",
        cache / name,
        assets[name].removeprefix("sha256:"),
    )
    with tarfile.open(archive) as tar:
        tar.extractall(cache, filter="data")
    return binary, build


def declared(paths: list[pathlib.Path]) -> dict[str, dict]:
    yq = re.search(
        r"docker\.io/mikefarah/yq:\S+",
        (ROOT / ".github" / "pins" / "Dockerfile").read_text(),
    ).group(0)
    models = {}
    for path in paths:
        with path.open("rb") as file:
            listed = json.loads(
                subprocess.run(
                    [
                        "docker",
                        "run",
                        "--rm",
                        "-i",
                        "--network",
                        "none",
                        yq,
                        "-o=json",
                        "-I=0",
                        ".models",
                    ],
                    stdin=file,
                    check=True,
                    capture_output=True,
                ).stdout
            )
        models.update(
            {model["name"]: model for model in listed or [] if isinstance(model, dict)}
        )
    return models


def files(model: dict, cache: pathlib.Path) -> dict[str, list[pathlib.Path]]:
    paths = {}
    for role, checkpoint in model["checkpoints"].items():
        repo = checkpoint["checkpoint"].split(":")[0]
        # A split model's shards sort with its first, the one llama.cpp loads, at the front.
        paths[role] = sorted(
            download(FILE.format(repo=repo, path=path), cache / repo / path, pin)
            for path, pin in checkpoint["files"].items()
        )
    return paths


def custom_args(text: str) -> list[str]:
    # As Lemonade v2026.50.10's parse_custom_args splits a model's llama-server arguments.
    tokens = []
    current = ""
    quote = ""
    for char in text:
        if not quote and char in "\"'":
            quote = char
        elif quote and char == quote:
            quote = ""
        elif not quote and char == " ":
            if current:
                tokens.append(current)
            current = ""
        else:
            current += char
    if current:
        tokens.append(current)
    return tokens


def flags(tokens: list[str]) -> dict[str, list[str]]:
    # As Lemonade's build_custom_args_map: each flag, without an =value, to its last occurrence's values.
    given = {}
    flag = ""
    for token in tokens:
        if token.startswith("-") and not NUMBER.fullmatch(token):
            flag, equals, value = token.partition("=")
            # llama.cpp reads a long option's underscores as dashes.
            if flag.startswith("--"):
                flag = flag.replace("_", "-")
            given[flag] = [value] if equals else []
        elif flag:
            given[flag].append(token)
    return given


def launched(tokens: list[str]) -> list[str]:
    # llama-server reads no flag=value, so a flag's value goes apart, as Lemonade writes merged arguments.
    split = []
    for token in tokens:
        flag, equals, value = token.partition("=")
        if token.startswith("-") and not NUMBER.fullmatch(token) and equals:
            split += [flag, value]
        else:
            split.append(token)
    return split


def speculative(model: dict) -> str | None:
    # Lemonade adds a draft model, or --spec-type, for these (llamacpp_server.cpp), whose buffers this doesn't start.
    if "draft" in model["checkpoints"]:
        return "a draft model"
    labels = set(model.get("labels", [])) & {"mtp", "dflash"}
    return f"the {min(labels)} label" if labels else None


def status(pid: int) -> dict[str, float]:
    fields = {}
    for line in pathlib.Path(f"/proc/{pid}/status").read_text().splitlines():
        key, _, value = line.partition(":")
        if key in ("RssAnon", "RssFile", "VmHWM"):
            fields[key] = int(value.split()[0]) / 1024
    return fields


def measure(
    binary: pathlib.Path, command: list[str], log: pathlib.Path
) -> dict[str, float]:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    process = subprocess.Popen(
        [str(binary), "-lv", "4", "--host", "127.0.0.1", "--port", str(port), *command],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        # Some tokenizers' metadata dumps cut a character in two.
        errors="replace",
    )
    found = {
        "repack": 0.0,
        "mapped": 0.0,
        "kv": 0.0,
        "recurrent": 0.0,
        "output": 0.0,
        "projector": 0.0,
    }
    try:
        with log.open("w", encoding="utf-8") as kept:
            for line in process.stdout:
                kept.write(line)
                if match := REPACK.search(line):
                    found["repack"] += float(match.group(1))
                if match := MAPPED.search(line):
                    found["mapped"] += float(match.group(1))
                if match := COMPUTE.search(line):
                    found["compute"] = float(match.group(1))
                if match := UBATCH.search(line):
                    found["ubatch"] = int(match.group(1))
                if match := KV.search(line):
                    found["kv"] += float(match.group(1))
                if match := RECURRENT.search(line):
                    found["recurrent"] += float(match.group(1))
                if match := OUTPUT.search(line):
                    found["output"] += float(match.group(1))
                if match := PROJECTOR.search(line):
                    found["projector"] += float(match.group(1))
                if LOADED.search(line):
                    time.sleep(1)
                    found.update(status(process.pid))
                    break
    finally:
        process.kill()
        process.wait()
    if "compute" not in found or "ubatch" not in found or "RssAnon" not in found:
        raise SystemExit(
            f"llama-server printed no compute buffer or n_ubatch, or didn't load: {' '.join(command)}"
        )
    return found


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--model",
        action="append",
        required=True,
        help="a model's name; repeat for more",
    )
    parser.add_argument(
        "--values",
        type=pathlib.Path,
        action="append",
        default=[],
        help="a values file whose full models entries count beside the catalog's; repeat for more",
    )
    parser.add_argument(
        "--cache", type=pathlib.Path, required=True, help="where downloads are kept"
    )
    parser.add_argument(
        "--logs",
        type=pathlib.Path,
        required=True,
        help="where each llama-server run's output is kept, as the record of what it measured",
    )
    parser.add_argument(
        "--parallel", type=int, default=4, help="slots, as values.yaml's engineParallel"
    )
    parser.add_argument(
        "--no-repack",
        action="store_true",
        help="keep the weights mapped, for a model whose repacked copy doesn't fit in memory",
    )
    parser.add_argument(
        "--contexts",
        type=int,
        nargs=2,
        default=[4096, 8192],
        help="two ctxSize values to measure at",
    )
    args = parser.parse_args()
    args.logs.mkdir(parents=True, exist_ok=True)

    models = declared([CHART / "catalog.yaml", *args.values])
    binary, build = llama_server(args.cache)
    for name in args.model:
        model = models[name]
        if model["recipe"] not in ("llamacpp", "llamacpp-hrx"):
            raise SystemExit(
                f"{name}'s recipe is {model['recipe']}; this measures llama.cpp's compute buffer only"
            )
        if reason := speculative(model):
            raise SystemExit(
                f"{name} runs with {reason}, so Lemonade starts speculative decoding, whose buffers this doesn't measure"
            )
        paths = files(model, args.cache)
        options = model.get("recipeOptions", {})
        extra = custom_args(
            options.get(
                {"llamacpp": "llamacpp_args", "llamacpp-hrx": "hrx_args"}[
                    model["recipe"]
                ],
                "",
            )
        )
        batch_set = {"-b", "--batch-size", "-ub", "--ubatch-size"} & flags(extra).keys()
        labels = model.get("labels", [])
        files_mib = math.ceil(
            sum(path.stat().st_size for role in paths.values() for path in role) / 2**20
        )
        weights = model.get("weightsMiB", files_mib)
        runs = []
        for context in args.contexts:
            command = [
                "-m",
                str(paths["main"][0]),
                "--ctx-size",
                str(context * args.parallel),
            ]
            command += [
                "--parallel",
                str(args.parallel),
                "-fa",
                "on",
                "--cache-ram",
                "0",
            ]
            if "mmproj" in paths:
                command += ["--mmproj", str(paths["mmproj"][0])]
            if "embeddings" in labels or "embedding" in labels:
                command.append("--embeddings")
            if "reranking" in labels:
                command.append("--reranking")
            if not batch_set and {"embeddings", "embedding", "reranking"} & set(labels):
                command += ["-b", str(context), "-ub", str(context)]
            elif not batch_set and model.get("moe"):
                command += ["-b", "2048", "-ub", "2048"]
            command += launched(extra)
            if args.no_repack:
                command.append("--no-repack")
            runs.append(
                (context, measure(binary, command, args.logs / f"{name}-{context}.log"))
            )
        (low, first), (high, second) = runs
        # The KV cache grows with the context only in the layers that attend to all of it.
        measured_kv = (
            (second["kv"] - first["kv"]) * 1024 / ((high - low) * args.parallel)
        )
        kv_per_token = model.get("kvCacheKiBPerToken", math.ceil(round(measured_kv, 2)))
        per_token = []
        per_slot = []
        for context, found in runs:
            # llama.cpp's own n_ubatch, after it caps the batch the arguments ask for.
            ubatch = found["ubatch"]
            kib = found["compute"] * 1024 / ubatch - context * 2 / 1024
            per_token.append(kib)
            slot = (
                found["kv"] + found["recurrent"] + found["output"]
            ) / args.parallel - kv_per_token * context / 1024
            per_slot.append(slot)
            # Mapped pages stay in use; the file pages a repack read are page cache the kernel may reclaim.
            beyond = (
                found["RssAnon"]
                + found["mapped"]
                - weights
                - found["kv"]
                - found["recurrent"]
                - found["output"]
                - found["compute"]
                - found["projector"]
            )
            print(
                f"{name}: llama.cpp {build}, ctxSize {context}, {args.parallel} slots, n_ubatch {ubatch}: "
                f"compute {found['compute']:.2f} MiB ({kib:.2f} KiB per ubatch token beyond the mask), "
                f"KV {found['kv']:.0f} MiB, recurrent state {found['recurrent']:.2f} MiB, "
                f"output {found['output']:.2f} MiB, "
                f"projector compute {found['projector']:.2f} MiB, weights repacked {found['repack']:.0f} and mapped "
                f"{found['mapped']:.0f} MiB, process RssAnon {found['RssAnon']:.0f} MiB; RssAnon and mapped weights "
                f"are {beyond:.0f} MiB beyond weightsMiB {weights}, KV, recurrent state, and output and compute buffers"
            )
        if max(per_token) - min(per_token) > 1:
            raise SystemExit(
                f"{name}: computeKiBPerToken differs across contexts: {per_token}"
            )
        if max(per_slot) - min(per_slot) > 1:
            raise SystemExit(
                f"{name}: the KV cache beyond kvCacheKiBPerToken differs across contexts: {per_slot}"
            )
        projector = [found["projector"] for _, found in runs]
        if "mmproj" in paths and (
            min(projector) == 0 or max(projector) - min(projector) > 1
        ):
            raise SystemExit(
                f"{name}: the projector's compute buffer is missing or differs across contexts: {projector}"
            )
        print(
            f"{name}: files {files_mib} MiB; KV cache {measured_kv:.2f} KiB per token of context"
        )
        print(f"{name}, for its models entry:")
        print(f"    weightsMiB: {weights}")
        print(f"    kvCacheKiBPerToken: {kv_per_token}")
        print(f"    kvCacheMiBPerSlot: {max(0, math.ceil(round(max(per_slot), 2)))}")
        print(f"    computeKiBPerToken: {math.ceil(max(per_token))}")
        if "mmproj" in paths:
            print(f"    computeMiB: {math.ceil(max(projector))}")


if __name__ == "__main__":
    main()
