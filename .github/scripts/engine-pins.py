"""Pins the engine builds the slim Lemonade image may install, by SHA-256, for the Lemonade image values.yaml pins.

Lemonade checks a build it downloads against backend_versions.json's checksums, and for a GitHub release asset it
doesn't pin, against the digest GitHub reports at download time, which a replaced asset changes too. AMD's ROCm
runtime tarballs it doesn't check at all. This writes deploy/lemonade/engine-pins.json, which the slim image's
Dockerfile merges into Lemonade's checksums: every Linux asset of the llama.cpp, whisper.cpp, stable-diffusion.cpp,
and Kokoro releases the chart's backends select, and every Linux ROCm runtime tarball, each downloaded and hashed
here. A GitHub asset must also match GitHub's digest, and a tarball Lemonade's ModelScope mirror pins, that pin.
--check downloads no build: it fetches GitHub's release listings and AMD's tarballs' headers, and fails on an asset
whose GitHub digest, or a tarball whose ETag or size, no longer matches what was pinned or is gone, an unpinned Linux
asset or published tarball, or a build Lemonade selects at another release.
"""

import argparse
import concurrent.futures
import hashlib
import json
import os
import pathlib
import re
import sys
import time
import urllib.error
import urllib.request
from collections.abc import Callable

ROOT = pathlib.Path(__file__).resolve().parents[2]
PINS = ROOT / "deploy" / "lemonade" / "engine-pins.json"
VERSIONS = "https://raw.githubusercontent.com/lemonade-sdk/lemonade/{tag}/src/cpp/resources/backend_versions.json"
RELEASE = "https://api.github.com/repos/{repo}/releases/tags/{tag}"
ASSET = "https://github.com/{repo}/releases/download/{tag}/{name}"
THEROCK = "https://stable.repo.amd.com/rocm/core/tarball/{name}"
# Each recipe and backend the chart's backends select, with the release repository Lemonade installs it from
# (get_install_params in each backend's server.cpp).
BUILDS = {
    "llamacpp.cpu": "ggml-org/llama.cpp",
    "llamacpp.vulkan": "ggml-org/llama.cpp",
    "llamacpp.rocm-stable": "lemonade-sdk/llama.cpp",
    "llamacpp.rocm-nightly": "lemonade-sdk/llamacpp-rocm",
    "llamacpp.cuda": "lemonade-sdk/llama.cpp",
    "whispercpp.cpu": "lemonade-sdk/whisper.cpp-rocm",
    "whispercpp.vulkan": "lemonade-sdk/whisper.cpp-rocm",
    "whispercpp.rocm": "lemonade-sdk/whisper.cpp-rocm",
    "sd-cpp.cpu": "lemonade-sdk/stable-diffusion.cpp",
    "sd-cpp.vulkan": "lemonade-sdk/stable-diffusion.cpp",
    "sd-cpp.rocm-stable": "lemonade-sdk/stable-diffusion.cpp",
    "sd-cpp.cuda": "lemonade-sdk/stable-diffusion.cpp",
    "kokoro.cpu": "lemonade-sdk/Kokoros",
}
# The engine builds in a release, as Lemonade names them, apart from its CUDA runtimes and test reports.
ENGINE = re.compile(r"^(llama|whisper|sd|kokoros)-.*(ubuntu|linux|Linux)")
RETRIED = (429, 500, 502, 503, 504)


def get(url: str, headers: dict[str, str] | None = None) -> bytes:
    for attempt in range(6):
        try:
            with urllib.request.urlopen(
                urllib.request.Request(url, headers=headers or {}), timeout=60
            ) as answer:
                return answer.read()
        except urllib.error.HTTPError as error:
            if error.code not in RETRIED or attempt == 5:
                raise
        except urllib.error.URLError:
            if attempt == 5:
                raise
        time.sleep(2**attempt)
    raise AssertionError


def hashed(url: str) -> str:
    digest = hashlib.sha256()
    for attempt in range(6):
        try:
            digest = hashlib.sha256()
            with urllib.request.urlopen(url, timeout=120) as answer:
                for block in iter(lambda: answer.read(1 << 22), b""):
                    digest.update(block)
            return "sha256:" + digest.hexdigest()
        except (urllib.error.URLError, TimeoutError, ConnectionError):
            if attempt == 5:
                raise
            time.sleep(2**attempt)
    raise AssertionError


def github(repo: str, tag: str) -> dict[str, str]:
    headers = {"Accept": "application/vnd.github+json"}
    if token := os.environ.get("GITHUB_TOKEN"):
        headers["Authorization"] = f"Bearer {token}"
    release = json.loads(get(RELEASE.format(repo=repo, tag=tag), headers))
    return {
        asset["name"]: asset.get("digest") or ""
        for asset in release["assets"]
        if ENGINE.match(asset["name"])
    }


def therock_names(versions: dict) -> list[str]:
    rock = versions["therock"]
    variants = {rock["url_mapping"].get(arch, arch) for arch in rock["architectures"]}
    return sorted(
        f"therock-dist-linux-{variant}-{rock['version']}.tar.gz" for variant in variants
    )


def head(name: str) -> dict | None:
    """AMD's S3 ETag and size of a ROCm runtime tarball, which change when it's replaced; None if unpublished."""
    try:
        with urllib.request.urlopen(
            urllib.request.Request(THEROCK.format(name=name), method="HEAD"), timeout=60
        ) as answer:
            return {
                "etag": answer.headers["ETag"],
                "size": int(answer.headers["Content-Length"]),
            }
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
        return None


def selected(versions: dict) -> dict[str, set[str]]:
    releases: dict[str, set[str]] = {}
    for build, repo in BUILDS.items():
        recipe, backend = build.split(".")
        releases.setdefault(repo, set()).add(versions[recipe][backend])
    return releases


def write(tag: str, versions: dict) -> dict:
    jobs = {}
    pins: dict = {
        "lemonade": tag,
        "builds": BUILDS,
        "checksums": {"github": {}, "therock": {}},
        "heads": {},
    }
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        for repo, tags in sorted(selected(versions).items()):
            for release in sorted(tags):
                for name, published in github(repo, release).items():
                    if not published:
                        sys.exit(f"{repo}@{release}/{name}: GitHub lists no digest")
                    url = ASSET.format(repo=repo, tag=release, name=name)
                    jobs[(repo, release, name)] = (pool.submit(hashed, url), published)
        mirror = (
            versions["checksums"]
            .get("modelscope", {})
            .get("therock", {})
            .get(versions["therock"]["version"], {})
        )
        for name in therock_names(versions):
            if (published := head(name)) is None:
                print(
                    f"{name}: AMD doesn't publish it, so Lemonade can't install it",
                    file=sys.stderr,
                )
                continue
            pins["heads"][name] = published
            jobs[("therock", versions["therock"]["version"], name)] = (
                pool.submit(hashed, THEROCK.format(name=name)),
                mirror.get(name, ""),
            )
        for (repo, release, name), (future, expected) in sorted(jobs.items()):
            digest = future.result()
            if expected and digest != expected:
                sys.exit(
                    f"{repo} {release}/{name}: downloaded {digest}, but {expected} is published for it"
                )
            section = (
                pins["checksums"]["therock"]
                if repo == "therock"
                else pins["checksums"]["github"].setdefault(repo, {})
            )
            section.setdefault(release, {})[name] = digest
            print(f"{repo} {release}/{name}: {digest}", file=sys.stderr)
    return pins


def check(
    tag: str,
    versions: dict,
    pins: dict,
    listed: Callable[[str, str], dict[str, str]],
    served: Callable[[str], dict | None],
) -> list[str]:
    problems = []
    if pins["lemonade"] != tag:
        problems.append(
            f"the pins are for Lemonade {pins['lemonade']}, not values.yaml's {tag}"
        )
    if pins["builds"] != BUILDS:
        problems.append("the pins' builds aren't engine-pins.py's")
    pinned = pins["checksums"]["github"]
    for repo, tags in sorted(selected(versions).items()):
        for release in sorted(tags):
            ours = pinned.get(repo, {}).get(release)
            if not ours:
                problems.append(
                    f"{repo}@{release}, which Lemonade {tag} installs, has no pins"
                )
                continue
            listing = listed(repo, release)
            for name in sorted(set(listing) | set(ours)):
                published = listing.get(name)
                if name not in ours:
                    problems.append(f"{repo}@{release}/{name} is unpinned")
                elif published is None:
                    problems.append(
                        f"{repo}@{release}/{name} is pinned, but GitHub no longer lists it"
                    )
                elif published != ours[name]:
                    problems.append(
                        f"{repo}@{release}/{name}: GitHub now lists {published or 'no digest'}, pinned {ours[name]}"
                    )
    rock = pins["checksums"]["therock"].get(versions["therock"]["version"], {})
    if not rock:
        problems.append(
            f"the ROCm runtime {versions['therock']['version']}, which Lemonade {tag} installs, has no pins"
        )
    for name in sorted(set(therock_names(versions)) | set(rock)):
        published = served(name)
        if name not in rock:
            if published is not None:
                problems.append(f"{name}, which AMD publishes, is unpinned")
        elif published is None:
            problems.append(f"{name} is pinned, but AMD no longer serves it")
        elif published != pins["heads"].get(name):
            problems.append(
                f"{name}: AMD now serves {published}, pinned {pins['heads'].get(name)}"
            )
    return problems


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--check",
        action="store_true",
        help="check the pins against GitHub, downloading no build",
    )
    args = parser.parse_args()
    values = (ROOT / "deploy" / "chart" / "lemonnetes" / "values.yaml").read_text()
    tag = re.search(
        r"^image: ghcr\.io/lemonade-sdk/lemonade-server:(v[^@\s]+)@",
        values,
        re.MULTILINE,
    ).group(1)
    versions = json.loads(get(VERSIONS.format(tag=tag)))
    if args.check:
        problems = check(tag, versions, json.loads(PINS.read_text()), github, head)
        for problem in problems:
            print(f"::error::{problem}")
        if problems:
            sys.exit(
                "Run python3 .github/scripts/engine-pins.py, and commit deploy/lemonade/engine-pins.json."
            )
        print(f"The engine pins match GitHub's digests and Lemonade {tag}'s builds.")
        return
    PINS.write_text(json.dumps(write(tag, versions), indent=1, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
