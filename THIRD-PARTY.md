# Third-party software

Lemonnetes is under the [Apache License 2.0](LICENSE). Its gateway, its docs fetcher, its slim Lemonade image, and its `l8s` CLI hold third-party code, and its docs use third-party models; this page lists both.

## What a release publishes

- **The chart**, `lemonnetes-<version>.tgz`, also on ghcr.io: Lemonnetes's own templates, and [zot's chart](https://github.com/project-zot/helm-charts), under Apache-2.0, for the registry several hosts pull from. It runs Lemonade's image, or with `slim` the slim Lemonade image below, zot's, and ORAS's, which pushes models and builds to zot; Lemonnetes doesn't publish Lemonade's, zot's, or ORAS's, and they're under their own licenses. With tools on, it also runs agentgateway's image, under Apache-2.0, and distroless Python's Debian 13 debug image for the code runner's sandboxes, under Python's and Debian's licenses, with BusyBox, under the GPL version 2, and with the docs fetcher's hosts listed, Envoy's distroless image, under Apache-2.0; none of them is published by Lemonnetes. agent-sandbox, which a cluster admin installs from its own release, is under Apache-2.0.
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
  - in the Windows CLI for amd64: the MinGW-w64 runtime, under the Zope Public License 2.1 and permissive licenses, winpthreads, under MIT and BSD-3-Clause, and GCC's runtime library, under the GPL version 3 with the GCC Runtime Library Exception;
  - in the Windows CLI for arm64: the MinGW-w64 runtime, zig's own runtime code, and LLVM's libunwind;
  - in the macOS CLI, none: it calls macOS's own libraries.

None of this code is copyleft except GCC's runtime library, whose exception lets the Windows CLI be distributed under any terms. So redistributing the gateway's image or the CLI as published obliges no offer of source code, only the notices passed on with it.

## What Plasm's image contains

No release publishes it: an operator builds it from [deploy/plasm](deploy/plasm/Dockerfile), as the [Plasm playbook](docs/playbooks/plasm.md) says. It holds [Plasm](https://github.com/ROCm/plasm)'s engine, front, and tokenizer, under MIT, with Plasm's license at `/opt/plasm/LICENSE`; llama.cpp's `src/unicode-data.cpp`, under MIT, with llama.cpp's license at `/opt/plasm/LICENSE.llama.cpp`; and the official Python image, under Python's and Debian's licenses.

## Models

Lemonnetes doesn't distribute models. Its docs use these, each under Apache-2.0 according to its Hugging Face card, which links Qwen's license:

| Model | License |
| --- | --- |
| [unsloth/Qwen3-0.6B-GGUF](https://huggingface.co/unsloth/Qwen3-0.6B-GGUF) | [Apache-2.0](https://huggingface.co/Qwen/Qwen3-0.6B/blob/main/LICENSE) |
| [unsloth/Qwen3-4B-Instruct-2507-GGUF](https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF) | [Apache-2.0](https://huggingface.co/Qwen/Qwen3-4B-Instruct-2507/blob/main/LICENSE) |
| [unsloth/Qwen3.6-35B-A3B-GGUF](https://huggingface.co/unsloth/Qwen3.6-35B-A3B-GGUF) | [Apache-2.0](https://huggingface.co/Qwen/Qwen3.6-35B-A3B/blob/main/LICENSE) |
| [unsloth/Qwen4-35B-A3B-GGUF](https://huggingface.co/unsloth/Qwen4-35B-A3B-GGUF) | [Apache-2.0](https://huggingface.co/Qwen/Qwen4-35B-A3B/blob/main/LICENSE) |

An operator who declares a model in the chart's values, or loads one into Lemonade, accepts that model's license.
