# Third-party software

Lemonnetes is under the [Apache License 2.0](LICENSE). Its gateway, its docs fetcher, its slim Lemonade image, and its `l8s` CLI hold third-party code, and its catalog and docs name third-party models; this page lists both.

## What a release publishes

- **The chart**, `lemonnetes-<version>.tgz`, also on ghcr.io: Lemonnetes's own templates, and [zot's chart](https://github.com/project-zot/helm-charts), under Apache-2.0, for the registry several hosts pull from. It runs Lemonade's image, or with `slim` the slim Lemonade image below, zot's, and ORAS's, which pushes models and builds to zot; Lemonnetes doesn't publish Lemonade's, zot's, or ORAS's, and they're under their own licenses. With tools on, it also runs agentgateway's image, under Apache-2.0, and the official Python image for the code runner's sandboxes, under Python's and Debian's licenses, and with the docs fetcher's hosts listed, Envoy's distroless image, under Apache-2.0; none of them is published by Lemonnetes. agent-sandbox, which a cluster admin installs from its own release, is under Apache-2.0.
- **The gateway's image**, `ghcr.io/lemonade-sdk/l8s-gateway`, for amd64 and arm64: on an empty base, only the gateway's and the code runner's statically linked binaries and the notices, at `/licenses/NOTICES.html`.
- **The docs fetcher's image**, `ghcr.io/lemonade-sdk/l8s-docs-fetch`, for amd64 and arm64: distroless Python's Debian 13 image, with Python 3.13 and the Debian packages it needs, each with its copyright file, glibc's LGPL among them; and the MCP project's fetch server, mcp-server-fetch, under MIT, with the 45 Python packages it needs, each with its license file beside its code. They're under MIT, MIT-0, BSD-3-Clause, Apache-2.0, PSF-2.0, CNRI-Python, and, for certifi, whose source the image carries, MPL-2.0. cryptography carries OpenSSL, under Apache-2.0, and lxml carries, linked statically, libxml2, libxslt, and libexslt, under MIT, zlib, under the Zlib license, and GNU libiconv, under the LGPL version 2.1. The image's SBOM lists each package, and `sources-<version>.tar` holds the source of its code under the LGPL, the GPL, the MPL, and Sleepycat's license.
- **The slim Lemonade image**, `ghcr.io/lemonade-sdk/l8s-lemonade`, for amd64 and arm64, which the chart runs by default: Lemonade's `lemond` and CLI from the same release's embeddable archives for each architecture, and its resources from the image `values.yaml` pins, under Apache-2.0, with Lemonade's license at `/usr/share/doc/lemonade/LICENSE` and its web app's bundled licenses beside the app; on Debian 13's slim image, with the Debian packages Lemonade and the chart's scripts run, each with its copyright file, the GPL's and the LGPL's among them, and Mesa's AMD Vulkan driver, RADV, at Lemonade's image's Mesa, 25.2.8, built from Debian's source of it without LLVM, with Mesa's copyright file at `/usr/share/doc/mesa/copyright`. The image's SBOM lists each package, and `lemonade-sources-<version>.tar` holds the source of its code under the GPL, the LGPL, the MPL, and Sleepycat's license.
- **The `l8s` CLI**, for Linux, macOS, and Windows, each on amd64 and arm64.
- **`NOTICES.html`**, the same notices the image carries: the license texts of all the third-party code below, and of zot's chart.
- **`sources-<version>.tar`**, the source of the docs fetcher's image's copyleft code: lxml's, with the GNU libiconv, libxml2, libxslt, and zlib releases its wheels are built from and the patch they apply; and Debian's source packages, at the image's versions, for glibc, GCC's runtime libraries, readline, libxcrypt, libnsl, keyutils, libtirpc, Berkeley DB, ca-certificates, base-files, and netbase. [sources.txt](deploy/docs-fetch/sources.txt) lists each file, with its SHA-256 and URL.
- **`lemonade-sources-<version>.tar`**, the source of the slim Lemonade image's copyleft code: Debian's source packages, at the image's versions, for the 46 of its packages' sources with code under the GPL, the LGPL, the MPL, or Sleepycat's license, such as glibc, GCC's runtime libraries, coreutils, Perl, and curl, and Mesa's, which RADV is built from. [deploy/lemonade/sources.txt](deploy/lemonade/sources.txt) lists each file, with its SHA-256 and URL.
- **`SHA256SUMS`**, each file's SHA-256.

`docker build --target notices --output <directory> crates` writes the notices for any commit.

## What the gateway, the code runner, and the CLI contain

Besides Lemonnetes's own code:

- **Rust crates**, each under Apache-2.0, MIT, BSD-3-Clause, ISC, Zlib, or Unicode-3.0, and the root certificates' data under CDLA-Permissive-2.0. CI refuses any other license, with [cargo-deny](crates/deny.toml).
- **Rust's standard library**, under Apache-2.0 or MIT, with the crates it's built from.
- **Runtimes**, linked statically:
  - in the gateway, the code runner, and the Linux CLI: musl and zig's own runtime code, under MIT, and LLVM's libunwind, under Apache-2.0 with LLVM's exception;
  - in the Windows CLIs: the MinGW-w64 runtime, under the Zope Public License 2.1 and permissive licenses, zig's own runtime code, and LLVM's libunwind;
  - in the macOS CLI, none: it calls macOS's own libraries.

None of this code is copyleft. So redistributing the gateway's image or the CLI as published obliges no offer of source code, only the notices passed on with it.

## What you build yourself

- **AMD's DRA driver's image,** from [deploy/amd-dra](deploy/amd-dra/Dockerfile), which Lemonnetes doesn't publish: [ROCm/k8s-gpu-dra-driver](https://github.com/ROCm/k8s-gpu-dra-driver) at a pinned commit, under Apache-2.0, with its license at `/usr/share/doc/k8s-gpu-dra-driver/LICENSE`, and the libraries its source carries prebuilt from ROCm: AMD SMI, under MIT, and ROCm's builds of libdrm, under MIT, and of libnl and libmnl, under the LGPL version 2.1. It's on Debian 13's slim image, with kmod, and each Debian package has its copyright file.

## Models

Lemonnetes doesn't distribute models. Its catalog and docs name these, by Hugging Face repository, each under the license its card states:

- **Apache-2.0:** `black-forest-labs/FLUX.2-klein-4B`; `Comfy-Org/Qwen-Image_ComfyUI`, `Comfy-Org/vae-text-encorder-for-flux-klein-4b`, and `Comfy-Org/z_image_turbo`; `ggml-org/gpt-oss-20b-GGUF`, `gpt-oss-120b-GGUF`, `Qwen2.5-VL-3B-Instruct-GGUF`, and `Qwen2.5-VL-7B-Instruct-GGUF`; `IFM/K2-Horizon-0.9B-GGUF`, `3.7B-GGUF`, and `7B-GGUF`; `janhq/Jan-v1-4B-GGUF`; `Menlo/Jan-nano-128k-gguf`; `mikkoph/kokoro-onnx`; `mistralai/Devstral-Small-2507_gguf` and `Ministral-3-3B-Instruct-2512-GGUF`; `nomic-ai/nomic-embed-text-v1-GGUF` and `v2-moe-GGUF`; `pqnet/bge-reranker-v2-m3-Q8_0-GGUF`; `prism-ml/Bonsai-1.7B-gguf`, `4B-gguf`, and `8B-gguf`; `Qwen/Qwen2.5-Coder-32B-Instruct-GGUF`, `Qwen3-Embedding-0.6B-GGUF`, `4B-GGUF`, and `8B-GGUF`, and `Qwen3-VL-4B-Instruct-GGUF` and `8B-Instruct-GGUF`; and from `unsloth/`, `flint-GGUF`, `gemma-4-E2B-it-GGUF`, `E4B-it-GGUF`, `12b-it-GGUF`, `26B-A4B-it-GGUF`, and `31B-it-GGUF` (with [Gemma 4's terms](https://ai.google.dev/gemma/docs/gemma_4_license)), `granite-4.0-h-tiny-GGUF`, `Inkling-2-Mini-GGUF`, `Muse-Glimmer-30B-GGUF`, `Qwen2.5-VL-7B-Instruct-GGUF`, every `Qwen3-`, `Qwen3.5-`, `Qwen3.6-`, `Qwen3.8-`, and `Qwen4-` repository, `Qwen-Image-GGUF` and `Qwen-Image-2512-GGUF`, and `SmolLM3-3B-128K-GGUF`.
- **MIT:** `ggerganov/whisper.cpp`; `ornith-ai/Ornith-1.5-9B-GGUF` and `35B-A3B-GGUF`; and `unsloth/DeepSeek-R1-0528-Qwen3-8B-GGUF`, `GLM-4.5-Air-GGUF`, `GLM-4.7-Flash-GGUF`, and `Phi-4-mini-instruct-GGUF`.
- **[LFM Open License v1.0](https://huggingface.co/LiquidAI/LFM2-1.2B-GGUF/blob/main/LICENSE):** every `LiquidAI/` repository, and `unsloth/LFM2.5-24B-A2B-GGUF`.
- **[Llama 3.2 Community License](https://www.llama.com/llama3_2/license/):** `unsloth/Llama-3.2-1B-Instruct-GGUF` and `3B-Instruct-GGUF`.
- **[Gemma Terms of Use](https://ai.google.dev/gemma/terms):** `ggml-org/gemma-3-4b-it-GGUF`.
- **[Health AI Developer Foundations terms](https://developers.google.com/health-ai-developer-foundations/terms):** `unsloth/medgemma-4b-it-GGUF` and `27b-it-GGUF`.
- **[NVIDIA Open Model License](https://www.nvidia.com/en-us/agreements/enterprise-software/nvidia-open-model-license/):** `unsloth/Nemotron-3-Nano-30B-A3B-GGUF`.
- **[OpenMDW 1.1](https://openmdw.ai/license/1-1/):** `unsloth/NVIDIA-Nemotron-3.5-Lightning-30B-A3B-GGUF`.
- **FLUX Non-Commercial License:** `Comfy-Org/vae-text-encorder-for-flux-klein-9b` and `unsloth/FLUX.2-klein-9B-GGUF`.
- **[Stability AI Community License](https://huggingface.co/stabilityai/sd-turbo/blob/main/LICENSE.md):** `stabilityai/sd-turbo` and `sdxl-turbo`.
- **CreativeML OpenRAIL++-M:** `stabilityai/stable-diffusion-xl-base-1.0`.
- **CreativeML OpenRAIL-M:** `stable-diffusion-v1-5/stable-diffusion-v1-5`.

An operator who declares a model in the chart's values, or loads one into Lemonade, accepts that model's license.
