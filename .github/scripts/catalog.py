"""Writes the chart's catalog.yaml from Lemonade's model list, at the Lemonade image values.yaml pins.

Each model Lemonade suggests on a recipe Lemonnetes checks gets every file's pin and size from Hugging
Face's listing, and a GGUF model its expert count and KV cache per token from its header, which is what
llama.cpp reads, and whether it thinks from its chat template. Files resolve as Lemonade resolves them, and
the download Job checks each against its pin, so a file this gets wrong fails the download rather than
serving unpinned. A run records what it read in catalog-inputs.json, and --offline writes the catalog from
that record alone. The record also keeps two maps a run doesn't fetch. The measured map holds what can't be
read from a file: an engine's memory on the CPU beyond its weights and KV cache, from measure-compute.py or
findings.md, by the pin of the main checkpoint's largest file, with every pin it was measured with. An entry
holds only while a model's pins are all those, so a new file of any role drops its measurement. The cards
map is a reviewed reading of each model's card: its recommended sampling, and whether it always thinks.
"""

import argparse
import concurrent.futures
import hashlib
import json
import pathlib
import re
import struct
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

CHART = pathlib.Path(__file__).resolve().parents[2] / "deploy" / "chart" / "lemonnetes"
LEMONADE = "https://raw.githubusercontent.com/lemonade-sdk/lemonade/{tag}/src/cpp/resources/server_models.json"
REVISION = "https://huggingface.co/api/models/{repo}/revision/main"
TREE = "https://huggingface.co/api/models/{repo}/tree/{revision}?recursive=true"
FILE = "https://huggingface.co/{repo}/resolve/{revision}/{path}"
RETRIED = (429, 500, 502, 503, 504)

# The recipes CI serves on the CPU; docs/design.md's "Every recipe Lemonade serves on Linux" gives the others.
RECIPES = ("llamacpp", "whispercpp", "kokoro", "sd-cpp")
# Labels of models for routes neither the gateway nor the playbooks serve.
UNSERVED = ("video", "upscaling")
# Roles Lemonade fetches only at first use on an NPU, never in the download Job.
LAZY = {"whispercpp": {"npu_cache"}}
# llama.cpp b12973 keeps no KV cache for these encoders (llama_model::create_memory).
ENCODERS = {
    "bert",
    "jina-bert-v2",
    "jina-bert-v3",
    "nomic-bert",
    "nomic-bert-moe",
    "neo-bert",
    "eurobert",
    "modern-bert",
    "gemma-embedding",
}
# llama.cpp b12973 points each layer of these drafts at the target's KV cache, keeping none of its own
# (llama_model::create_memory).
SHARED_CACHE_DRAFTS = {"gemma4-assistant"}
# Which layers attend to the whole context, where a GGUF doesn't say, as llama.cpp b12973 sets in its
# src/models: every nth one beside sliding-window layers, or beside recurrent ones.
SLIDING_PERIOD = {"gemma3": 6, "gpt-oss": 2, "muse-glimmer": 4, "phi3": 1}
FULL_ATTENTION_INTERVAL = {"qwen3next": 4}
# Sizes measured on the CPU, which the measured map holds: llama.cpp's compute buffer per batch token, fixed
# KV cache and recurrent state per slot, and a vision projector's compute buffer, or another engine's memory
# beyond its weights.
MEASURED = ("kvCacheMiBPerSlot", "computeKiBPerToken", "computeMiB")
# Lemonade's quantization token, from src/cpp/server/hf_variants.cpp.
QUANT = re.compile(
    r"(?:^|[-._/])((?:UD[-_])?(?:Q\d+(?:_\d)?(?:_K)?(?:_(?:M|S|L|XL|XXL))?|IQ\d+(?:_(?:M|S|L|XS|XXS|NL))?"
    r"|F(?:16|32)|BF16|MXFP\d+(?:_MOE)?))(?=[-._/]|\.gguf$|$)",
    re.IGNORECASE,
)
SHARD = re.compile(r"^(.+)[-._]\d{5}-of-\d{5}\.gguf$", re.IGNORECASE)
GGUF_SCALARS = {
    0: "B",
    1: "b",
    2: "H",
    3: "h",
    4: "I",
    5: "i",
    6: "f",
    7: "?",
    10: "Q",
    11: "q",
    12: "d",
}
# Contexts a slot of a chat model's engine on a device may get beyond the chart's 16,384, longest first. A slot's
# KV cache stays within what 16,384 gives Qwen3-4B's, at 144 KiB a token, and the engine, as the chart's fit check
# counts it, within the smallest of an R9700's VRAM and a Strix Halo's GTT, as l8s install reads them, it fits at
# 16,384.
CONTEXTS = (65536, 32768)
DEVICE_CONTEXT = 16384
SLOT_KV_KIB = 144 * DEVICE_CONTEXT
DEVICES_MIB = (32624, 64042)
# The sampling a card recommends that llama-server takes as a default, which a request's own fields override.
SAMPLING = ("temperature", "top_p", "top_k", "min_p", "presence_penalty")
PLAIN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/:+-]*$")


class Skip(Exception):
    """A model left out, or a value not derived, with the reason the output gives."""


def fetch(url: str, headers: dict[str, str] | None = None) -> tuple[bytes, str]:
    """The body at `url`, and its Link header, with retries while Hugging Face or GitHub is busy."""
    request = urllib.request.Request(url, headers=headers or {})
    for wait in (1, 2, 4, 8, 16, 0):
        try:
            with urllib.request.urlopen(request, timeout=60) as answer:
                return answer.read(), answer.headers.get("Link") or ""
        except urllib.error.HTTPError as error:
            if error.code not in RETRIED or not wait:
                raise
        except urllib.error.URLError:
            if not wait:
                raise
        time.sleep(wait)
    raise AssertionError("the last try raises")


class Inputs:
    """What the catalog is written from: Lemonade's list, and each repository's files, GGUF headers,
    and chat templates, fetched into `recorded` when `live`, or else read back from it; and a
    reviewed reading of model cards, which a live run keeps."""

    def __init__(self, recorded: dict | None, measured: dict, cards: dict) -> None:
        self.live = recorded is None
        self.recorded = recorded or {
            "lemonade": "",
            "models": {},
            "repositories": {},
            "revisions": {},
            "headers": {},
            "templates": {},
            "texts": {},
            "cards": cards,
            "measured": measured,
        }
        self.listed: dict[str, dict[str, list] | None] = {}
        self.used: set[tuple[str, str]] = set()
        self.measured: set[str] = set()

    def read(self, section: str, key: str):
        if key not in self.recorded[section]:
            sys.exit(
                f"the recorded inputs lack {section} {key}: run catalog.py without --offline"
            )
        return self.recorded[section][key]

    def models(self, tag: str) -> dict:
        if self.live:
            self.recorded["lemonade"] = tag
            self.recorded["models"] = json.loads(fetch(LEMONADE.format(tag=tag))[0])
        return self.recorded["models"]

    def files(self, repo: str) -> dict[str, list]:
        """Each file's size and, where Hugging Face lists it, SHA-256, by path, at the commit its
        main branch is at, which the record keeps."""
        if repo not in self.listed:
            if not self.live:
                self.listed[repo] = self.read("repositories", repo)
            else:
                files: dict[str, list] | None = {}
                try:
                    revision = json.loads(fetch(REVISION.format(repo=repo))[0])["sha"]
                    self.recorded["revisions"][repo] = revision
                    url = TREE.format(repo=repo, revision=revision)
                except urllib.error.HTTPError as error:
                    if error.code not in (401, 403, 404):
                        raise
                    files, url = None, ""
                while url and files is not None:
                    try:
                        page, link = fetch(url)
                    except urllib.error.HTTPError as error:
                        if error.code not in (401, 403, 404):
                            raise
                        files = None
                        break
                    for e in json.loads(page):
                        if e["type"] == "file":
                            lfs = e.get("lfs", {})
                            files[e["path"]] = [
                                lfs.get("size", e["size"]),
                                lfs.get("oid"),
                            ]
                    following = re.search(r'<([^>]+)>;\s*rel="next"', link)
                    url = following.group(1) if following else ""
                self.listed[repo] = files
        if self.listed[repo] is None:
            raise Skip(f"Hugging Face doesn't list {repo} without an account")
        return self.listed[repo]

    def pin(self, repo: str, path: str) -> tuple[str, int]:
        size, sha256 = self.files(repo)[path]
        if sha256 is None and self.live and size <= 1 << 20:
            body, _ = fetch(
                FILE.format(
                    repo=repo,
                    revision=self.recorded["revisions"][repo],
                    path=urllib.parse.quote(path),
                )
            )
            sha256 = self.files(repo)[path][1] = hashlib.sha256(body).hexdigest()
        if sha256 is None:
            raise Skip(f"{repo}'s {path} has no SHA-256 in Hugging Face's listing")
        self.used.add((repo, path))
        return sha256, size

    def text(self, repo: str, path: str) -> str:
        key = f"{repo}:{path}"
        if self.live:
            self.recorded["texts"][key] = fetch(
                FILE.format(
                    repo=repo,
                    revision=self.recorded["revisions"][repo],
                    path=urllib.parse.quote(path),
                )
            )[0].decode()
        return self.read("texts", key)

    def header(self, repo: str, path: str) -> dict:
        """A GGUF's architecture and the metadata under its name."""
        key = f"{repo}:{path}"
        if self.live:
            metadata = Header(
                FILE.format(
                    repo=repo,
                    revision=self.recorded["revisions"][repo],
                    path=urllib.parse.quote(path),
                )
            ).read()
            arch = metadata["general.architecture"]
            self.recorded["headers"][key] = {
                k: v
                for k, v in metadata.items()
                if v is not None
                and (k == "general.architecture" or k.startswith(f"{arch}."))
            }
            # llama-server passes enable_thinking to every chat template, true unless --reasoning off.
            self.recorded["templates"][key] = "enable_thinking" in (
                metadata.get("tokenizer.chat_template") or ""
            )
        return self.read("headers", key)

    def switches_thinking(self, repo: str, path: str) -> bool:
        """Whether the GGUF's chat template reads enable_thinking."""
        return self.read("templates", f"{repo}:{path}")

    def write(self, path: pathlib.Path) -> None:
        """The record, one entry a line: each repository's pinned files with their size and pin,
        and its other GGUF files, which Lemonade chooses a variant among, by name alone."""
        self.recorded["measured"] = {
            pin: sizes
            for pin, sizes in self.recorded["measured"].items()
            if pin in self.measured
        }
        self.recorded["repositories"] = {
            repo: None
            if files is None
            else {
                p: v if (repo, p) in self.used else None
                for p, v in sorted(files.items())
                if p.lower().endswith(".gguf") or (repo, p) in self.used
            }
            for repo, files in sorted(self.listed.items())
        }
        self.recorded["revisions"] = {
            repo: self.recorded["revisions"][repo]
            for repo, files in self.listed.items()
            if files is not None
        }
        lines = ["{", f'  "lemonade": {json.dumps(self.recorded["lemonade"])},']
        for section in (
            "models",
            "repositories",
            "revisions",
            "headers",
            "templates",
            "texts",
            "cards",
            "measured",
        ):
            items = self.recorded[section].items()
            if section != "models":
                items = sorted(items)
            entries = [
                f"    {json.dumps(k)}: {json.dumps(v, sort_keys=section != 'models')}"
                for k, v in items
            ]
            lines += [
                f'  "{section}": {{',
                ",\n".join(entries),
                "  }" + ("" if section == "measured" else ","),
            ]
        path.write_text("\n".join(lines) + "\n}\n")


def quant(text: str) -> str:
    found = QUANT.search(text)
    return found.group(1).upper() if found else ""


def variants(paths: list[str]) -> dict[str, list[list[str]]]:
    """The GGUF variants of a repository by lowercase name, each its files, as Lemonade enumerates them."""
    ggufs = sorted(
        path
        for path in paths
        if path.lower().endswith(".gguf")
        and "mmproj" not in path.lower()
        and not re.match(
            r"(mtp-|dflash-)|.*-mtp-ud-|dflash\.gguf$", path.rsplit("/", 1)[-1].lower()
        )
    )
    found: dict[str, list[list[str]]] = {}
    folders: dict[str, list[str]] = {}
    roots: list[str] = []
    for path in ggufs:
        if path.find("/") > 0:
            folders.setdefault(path.split("/", 1)[0], []).append(path)
        else:
            roots.append(path)
    for folder, files in folders.items():
        found.setdefault((quant(folder) or folder).lower(), []).append(files)
    series: dict[str, list[str]] = {}
    series_quant: dict[str, str] = {}
    unmatched: list[str] = []
    for path in roots:
        token = quant(path)
        if not token:
            unmatched.append(path)
            continue
        shard = SHARD.match(path)
        key = shard.group(1) if shard else path
        series_quant.setdefault(key, token)
        series.setdefault(key, []).append(path)
    per_quant: dict[str, int] = {}
    for token in series_quant.values():
        per_quant[token] = per_quant.get(token, 0) + 1
    for key, files in series.items():
        token = series_quant[key]
        name = token if per_quant[token] == 1 else files[0].rsplit(".", 1)[0]
        found.setdefault(name.lower(), []).append(files)
    if not found:
        for path in unmatched:
            found.setdefault(path.lower(), []).append([path])
    return found


def resolve(recipe: str, checkpoint: str, inputs: Inputs) -> list[str]:
    """The files Lemonade downloads and lists for one checkpoint, as src/cpp/server/registry_files.cpp selects them."""
    repo, _, variant = checkpoint.partition(":")
    listed = inputs.files(repo)
    paths = list(listed)
    if recipe == "kokoro" and not variant:
        index = json.loads(inputs.text(repo, "index.json"))
        return ["index.json", index["model"], index["voices"]]
    if not variant:
        candidates = [
            p
            for p in paths
            if p.lower().endswith(".gguf") and "mmproj" not in p.lower()
        ]
        if len(candidates) != 1:
            raise Skip(
                f"{checkpoint} names no file, and Lemonade takes the first of {len(candidates)} by its listing's order"
            )
        return candidates
    if variant == "*":
        return sorted(p for p in paths if p.lower().endswith(".gguf"))
    if variant in listed:
        return [variant]
    if variant.lower().endswith((".gguf", ".bin", ".safetensors", ".pth", ".ckpt")):
        raise Skip(f"{checkpoint} isn't in its repository")
    matches = variants(paths).get(variant.lower(), [])
    if len(matches) == 1:
        return matches[0]
    if len(matches) > 1:
        raise Skip(f"{checkpoint} matches several of Lemonade's variants")
    suffixed = [
        p
        for p in paths
        if p.lower().endswith(f"{variant}.gguf".lower()) and "mmproj" not in p.lower()
    ]
    if len(suffixed) == 1:
        return suffixed
    if suffixed:
        raise Skip(f"{checkpoint} matches several files")
    ggufs = [p for p in paths if p.lower().endswith(".gguf")]
    folder = [p for p in ggufs if p.lower().startswith(f"{variant}/".lower())] or [
        p
        for p in ggufs
        if "/" in p
        and p.split("/", 1)[0]
        .lower()
        .endswith((f"-{variant}".lower(), f"_{variant}".lower()))
    ]
    folder.sort()
    if not folder:
        raise Skip(f"{checkpoint} matches no file")
    return folder


class Header:
    """A GGUF file's metadata, read from the start of the file in ranges."""

    def __init__(self, url: str) -> None:
        self.url = url
        self.data = b""
        self.at = 0

    def need(self, size: int) -> None:
        while len(self.data) < self.at + size:
            more = max(len(self.data), 1 << 21, self.at + size - len(self.data))
            self.data += fetch(
                self.url,
                {"Range": f"bytes={len(self.data)}-{len(self.data) + more - 1}"},
            )[0]

    def take(self, kind: str):
        size = struct.calcsize("<" + kind)
        self.need(size)
        (value,) = struct.unpack_from("<" + kind, self.data, self.at)
        self.at += size
        return value

    def text(self) -> str:
        size = self.take("Q")
        self.need(size)
        value = self.data[self.at : self.at + size].decode("utf-8", "replace")
        self.at += size
        return value

    def value(self, kind: int):
        if kind == 8:
            return self.text()
        if kind == 9:
            item = self.take("I")
            count = self.take("Q")
            if item in GGUF_SCALARS and count > 4096:
                skipped = struct.calcsize("<" + GGUF_SCALARS[item]) * count
                self.need(skipped)
                self.at += skipped
                return None
            return [self.value(item) for _ in range(count)]
        return self.take(GGUF_SCALARS[kind])

    def read(self) -> dict:
        if self.take("I") != 0x46554747:
            raise Skip(f"{self.url} isn't a GGUF file")
        self.take("I")
        self.take("Q")
        metadata = {}
        for _ in range(self.take("Q")):
            key = self.text()
            metadata[key] = self.value(self.take("I"))
        return metadata


def kv_cache(metadata: dict, mtp: bool) -> int:
    """Bytes of f16 KV cache a token takes in the layers that attend to the whole context, with the
    next-token-prediction layers' own cache when `mtp` turns llama.cpp's speculative decoding on."""
    arch = metadata["general.architecture"]
    key = {k.removeprefix(f"{arch}."): v for k, v in metadata.items()}
    if arch in ENCODERS or arch in SHARED_CACHE_DRAFTS:
        return 0
    # Under MLA, llama.cpp b12973 caches only the compressed K, which V is read from (llama_kv_cache).
    mla = bool(
        key.get("attention.key_length_mla") and key.get("attention.value_length_mla")
    )
    layers = key["block_count"]
    trunk = layers - key.get("nextn_predict_layers", 0)
    heads = key["attention.head_count"]
    heads = heads if isinstance(heads, list) else [heads] * layers
    kv_heads = key.get("attention.head_count_kv", heads)
    kv_heads = kv_heads if isinstance(kv_heads, list) else [kv_heads] * layers
    full = [True] * trunk
    recurrent = key.get("attention.recurrent_layers")
    interval = key.get("full_attention_interval", FULL_ATTENTION_INTERVAL.get(arch))
    if isinstance(recurrent, list):
        full = [not r for r in recurrent[:trunk]]
    elif interval:
        full = [(i + 1) % interval == 0 for i in range(trunk)]
    elif any(k.startswith("ssm.") for k in key) and not isinstance(
        key.get("attention.head_count_kv"), list
    ):
        raise Skip(
            f"{arch} mixes attention with recurrent layers its header doesn't mark"
        )
    pattern = key.get("attention.sliding_window_pattern")
    if isinstance(pattern, list):
        full = [
            f and not sliding for f, sliding in zip(full, pattern[:trunk], strict=True)
        ]
    elif key.get("attention.sliding_window"):
        if arch not in SLIDING_PERIOD:
            raise Skip(f"llama.cpp sets which of {arch}'s layers slide in its code")
        period = pattern or SLIDING_PERIOD[arch]
        full = [f and i % period == period - 1 for i, f in enumerate(full)]
    shared = key.get("attention.shared_kv_layers", 0)
    full = [f and i < layers - shared for i, f in enumerate(full)] + [mtp] * (
        layers - trunk
    )
    total = 0
    for i in range(layers):
        if full[i] and kv_heads[i]:
            head = key["embedding_length"] // heads[i]
            total += (
                kv_heads[i]
                * (
                    key.get("attention.key_length", head)
                    + (0 if mla else key.get("attention.value_length", head))
                )
                * 2
            )
    return total


def entry(
    name: str, model: dict, inputs: Inputs, slots: int, overhead: int
) -> tuple[dict, str]:
    """A catalog entry for Lemonade's `model`, with engines of `slots` slots, each taking `overhead` MiB of a GPU's
    memory beyond its weights and KV cache, and a note on any value left out."""
    recipe = model["recipe"]
    checkpoints = dict(model.get("checkpoints") or {"main": model["checkpoint"]})
    if "mmproj" in model:
        checkpoints["mmproj"] = (
            f"{checkpoints['main'].split(':', 1)[0]}:{model['mmproj']}"
        )
    for role in LAZY.get(recipe, ()):
        checkpoints.pop(role, None)
    pinned: dict[str, dict] = {}
    size = 0
    largest = (0, "")
    for role, checkpoint in checkpoints.items():
        repo = checkpoint.split(":", 1)[0]
        files = {}
        for path in resolve(recipe, checkpoint, inputs):
            sha256, length = inputs.pin(repo, path)
            files[path] = sha256
            size += length
            if role == "main":
                largest = max(largest, (length, sha256))
        # Lemonade registers a GGUF only with a variant, though its own list may name none.
        if ":" not in checkpoint and all(p.lower().endswith(".gguf") for p in files):
            checkpoint = f"{repo}:{next(iter(files))}"
        pinned[role] = {"checkpoint": checkpoint, "files": files}
    written: dict = {
        "name": name,
        "recipe": recipe,
        "weightsMiB": -(-size // (1 << 20)),
    }
    measured = inputs.recorded["measured"].get(largest[1], {})
    # A measurement holds only for the files it was taken with: a new pin of any role, such as an
    # mmproj's, drops it.
    pins = sorted({pin for role in pinned.values() for pin in role["files"].values()})
    if measured.get("pins") == pins:
        inputs.measured.add(largest[1])
        for key, value in measured.items():
            if key in MEASURED:
                written[key] = value
    note = ""
    if recipe == "llamacpp":
        kv = 0
        moe = False
        for role in ("main", "draft"):
            if role not in pinned:
                continue
            repo = pinned[role]["checkpoint"].split(":", 1)[0]
            first = next(iter(pinned[role]["files"]))
            metadata = inputs.header(repo, first)
            arch = metadata["general.architecture"]
            moe = moe or bool(metadata.get(f"{arch}.expert_count"))
            if role == "main":
                trained = metadata.get(f"{arch}.context_length", 0)
            try:
                if (
                    role == "draft"
                    and metadata.get(f"{arch}.nextn_predict_layers")
                    and arch not in SHARED_CACHE_DRAFTS
                ):
                    raise Skip(f"its draft, {arch}, is a next-token-prediction head")
                kv += kv_cache(metadata, "mtp" in model["labels"])
            except Skip as reason:
                note = f"kvCacheKiBPerToken not derived: {reason}"
        if not note:
            per_token = written["kvCacheKiBPerToken"] = -(-kv // 1024)
            engine = {
                c: written["weightsMiB"]
                + -(-per_token * c * slots // 1024)
                + written.get("kvCacheMiBPerSlot", 0) * slots
                + overhead
                for c in (DEVICE_CONTEXT, *CONTEXTS)
            }
            device = next((d for d in DEVICES_MIB if engine[DEVICE_CONTEXT] <= d), 0)
            fits = [
                c
                for c in CONTEXTS
                if c <= trained and per_token * c <= SLOT_KV_KIB and engine[c] <= device
            ]
            if fits and "chat" in model["labels"]:
                written["ctxSize"] = fits[0]
        if moe:
            written["moe"] = True
        repo = pinned["main"]["checkpoint"].split(":", 1)[0]
        card = inputs.recorded["cards"].get(name, {})
        if "chat" in model["labels"]:
            # A card that says it always thinks, or gives no reliable way off, wins over the template.
            if card.get("always"):
                written["thinking"] = "always"
            elif inputs.switches_thinking(repo, next(iter(pinned["main"]["files"]))):
                written["thinking"] = "optional"
            # Engines start without thinking where they can, so with the card's set for that mode.
            optional = written.get("thinking") == "optional"
            chosen = {
                "sampling": (card.get("nonThinking") if optional else None)
                or card.get("all"),
                "thinkingSampling": card.get("thinking") if optional else None,
            }
            for key, values in chosen.items():
                if values:
                    written[key] = {k: values[k] for k in SAMPLING if k in values}
    written["labels"] = model["labels"]
    if model.get("recipe_options"):
        written["recipeOptions"] = model["recipe_options"]
    written["checkpoints"] = pinned
    return written, note


def scalar(value) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return json.dumps(value)
    if PLAIN.match(value) and not re.match(
        r"^(true|false|null|yes|no|on|off|[-+.0-9eE]+)$", value, re.IGNORECASE
    ):
        return value
    return json.dumps(value)


def flow(value) -> str:
    if isinstance(value, list):
        return "[" + ", ".join(scalar(v) for v in value) + "]"
    return "{" + ", ".join(f"{scalar(k)}: {scalar(v)}" for k, v in value.items()) + "}"


def render(models: list[tuple[dict, str]], tag: str) -> str:
    lines = [
        f"# .github/scripts/catalog.py writes this from Lemonade {tag}'s suggested models on the recipes CI serves, and",
        "# Hugging Face; change the script, not this file. Each model is pinned by the SHA-256 Hugging Face lists for every",
        "# file, with its files' size, and a GGUF model its f16 KV cache per token in the layers that attend to the whole",
        "# context, or a comment says why not. A model measured on the CPU has its memory there beyond those, from",
        "# catalog-inputs.json's measured map; the chart serves a model on the CPU only if it has them. thinking:",
        "# optional marks a model whose chat template takes enable_thinking, and always one whose card says it always",
        "# thinks or gives no reliable way off. sampling is the card's for how its engines start, and thinkingSampling",
        "# its card's for a request that turns thinking on; catalog-inputs.json links each card.",
        "models:",
    ]
    for model, note in models:
        if note:
            lines.append(f"  # {note}")
        lines.append(f"  - name: {scalar(model['name'])}")
        for key in (
            "recipe",
            "weightsMiB",
            "kvCacheKiBPerToken",
            *MEASURED,
            "ctxSize",
            "moe",
            "thinking",
        ):
            if key in model:
                lines.append(f"    {key}: {scalar(model[key])}")
        lines.append(f"    labels: {flow(model['labels'])}")
        for key in ("sampling", "thinkingSampling", "recipeOptions"):
            if key in model:
                lines.append(f"    {key}: {flow(model[key])}")
        lines.append("    checkpoints:")
        for role, checkpoint in model["checkpoints"].items():
            lines.append(f"      {role}:")
            lines.append(f"        checkpoint: {scalar(checkpoint['checkpoint'])}")
            lines.append("        files:")
            for path, sha256 in checkpoint["files"].items():
                lines.append(f'          {scalar(path)}: "{sha256}"')
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--tag", help="Lemonade's release [default: the image values.yaml pins]"
    )
    parser.add_argument("--output", type=pathlib.Path, default=CHART / "catalog.yaml")
    parser.add_argument(
        "--inputs",
        type=pathlib.Path,
        default=pathlib.Path(__file__).with_name("catalog-inputs.json"),
        help="the record of what the catalog is written from, which a live run writes",
    )
    parser.add_argument(
        "--offline",
        action="store_true",
        help="write the catalog from the recorded inputs, fetching nothing",
    )
    args = parser.parse_args()
    values = (CHART / "values.yaml").read_text()
    pinned = re.search(
        r"^image: ghcr\.io/lemonade-sdk/lemonade-server:(v[^@\s]+)@",
        values,
        re.MULTILINE,
    ).group(1)
    tag = args.tag or pinned
    slots = int(re.search(r"^engineParallel: (\d+)$", values, re.MULTILINE).group(1))
    overhead = int(
        re.search(r"^engineOverheadMiB: (\d+)$", values, re.MULTILINE).group(1)
    )
    record = json.loads(args.inputs.read_text()) if args.inputs.exists() else {}
    inputs = Inputs(
        record if args.offline else None,
        record.setdefault("measured", {}),
        record.setdefault("cards", {}),
    )
    if args.offline and inputs.recorded["lemonade"] != tag:
        sys.exit(
            f"the catalog is for Lemonade {tag}, but the recorded inputs are Lemonade {inputs.recorded['lemonade']}'s: run catalog.py without --offline"
        )
    listed = inputs.models(tag)
    left_out: dict[str, list[str]] = {}
    chosen: dict[str, dict] = {}
    for lemonade_name, model in listed.items():
        reasons = [
            (model["recipe"] not in RECIPES, f"recipe {model['recipe']}"),
            (not model.get("suggested"), "not suggested"),
            (
                model.get("source", "huggingface") != "huggingface",
                f"from {model.get('source')}",
            ),
            (model.get("hf_load", False), "llama-server downloads its files itself"),
        ] + [(label in model["labels"], f"for {label}") for label in UNSERVED]
        reason = next((why for out, why in reasons if out), "")
        if reason:
            left_out.setdefault(reason, []).append(lemonade_name)
        else:
            chosen[lemonade_name] = model
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        futures = {
            name: pool.submit(entry, name, model, inputs, slots, overhead)
            for name, model in chosen.items()
        }
    models: list[tuple[dict, str]] = []
    for lemonade_name, future in futures.items():
        try:
            models.append(future.result())
        except Skip as skipped:
            left_out.setdefault(str(skipped), []).append(lemonade_name)
    args.output.write_text(render(models, tag))
    if inputs.live:
        inputs.write(args.inputs)
    print(
        f"{len(models)} models from Lemonade {tag}, {sum(1 for _, note in models if note)} with a value not derived. Left out:",
        file=sys.stderr,
    )
    for reason, lemonade_names in sorted(
        left_out.items(), key=lambda item: -len(item[1])
    ):
        print(f"  {reason}: {', '.join(lemonade_names)}", file=sys.stderr)


if __name__ == "__main__":
    main()
