<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/brand/wordmark.dark.svg">
    <img alt="Lemonnetes" src="docs/assets/brand/wordmark.light.svg" width="440">
  </picture>
</h1>

<h3 align="center">Refreshingly orchestrated local AI</h3>

<p align="center">
  <a href="https://discord.gg/Gw8EJc8fXw"><img alt="Discord" src="https://img.shields.io/badge/Discord-7289DA?logo=discord&logoColor=white"></a>
  <a href="https://github.com/lemonade-sdk/lemonnetes/releases"><img alt="Release" src="https://img.shields.io/github/v/release/lemonade-sdk/lemonnetes?include_prereleases"></a>
  <a href="https://github.com/lemonade-sdk/lemonnetes/actions/workflows/check.yml"><img alt="Check" src="https://github.com/lemonade-sdk/lemonnetes/actions/workflows/check.yml/badge.svg?branch=main&event=push"></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/lemonade-sdk/lemonnetes"><img alt="OpenSSF Scorecard" src="https://api.scorecard.dev/projects/github.com/lemonade-sdk/lemonnetes/badge"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/github/license/lemonade-sdk/lemonnetes"></a>
</p>

<h3 align="center">
  <a href="docs/playbooks/quickstart.md">Get started</a> |
  <a href="docs/playbooks/lemonade-on-kubernetes.md">Documentation</a> |
  <a href="docs/playbooks/blueprints/README.md">Blueprints</a> |
  <a href="ROADMAP.md">Roadmap</a> |
  <a href="https://discord.gg/Gw8EJc8fXw">Discord</a>
</h3>

Lemonade turns one computer into an AI server for you. Lemonnetes turns your computers into one private AI service for everyone.

- **Deciding for a team?** Chat and coding assistants on computers you own, with no cloud model. Each person gets a key you can turn off, and you start with one machine and add more as you grow. [What it protects](docs/security.md)
- **New to this?** Have a Linux PC with an AMD GPU, like a Strix Halo? Share its AI with your team, class, or household, and watch it work on a dashboard. [Quickstart](docs/playbooks/quickstart.md)
- **Using Lemonade?** The Lemonade you know, for many people and machines: a key per person, one URL for several computers, and agents in hardened workspaces. [How it compares](docs/compare.md)
- **Know Kubernetes?** A Helm chart and a Rust gateway for multi-tenant LLM serving on AMD GPUs: OpenAI and Anthropic APIs, routing by each key's label, MCP tools, and Prometheus metrics, on K3s or Kubernetes 1.36+ with NetworkPolicy. [How it works](docs/design.md)

> [!WARNING]
> 🍋 **Fresh-squeezed prototype.** Lemonnetes is great for homelabs and experiments, but it isn't ready for production yet. Releases may break things; their notes say how to upgrade.

<!-- The demo GIF goes here. -->

## What a release ships

- **The chart,** `oci://ghcr.io/lemonade-sdk/charts/lemonnetes`: Lemonade, one pod per computer, behind a gateway that routes each key only to its label's engines.
- **The CRDs chart,** `oci://ghcr.io/lemonade-sdk/charts/lemonnetes-crds`, for Helm-only upgrades.
- **The `l8s` CLI,** for installs, hosts, and keys.
- **Images:** the gateway, the docs fetcher, and a slim Lemonade.

Each has signed provenance; the CLI and images have SBOMs ([verify](docs/playbooks/lemonade-on-kubernetes.md#verify-a-release)).

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture.dark.svg">
  <img alt="alice's apps, with a key for research, and bob's browser, through Open WebUI and a Coder workspace holding a public key, reach the gateway on the K3s server. The gateway sends MCP calls to the tools and each request only to Lemonade engines of its key's exact label: the server's research and public engines, or host-2's public engine. Prometheus and Perses chart every host and the gateway." src="docs/assets/architecture.light.svg" width="720">
</picture>

## Built on

<p align="center">
  <b>Runs on</b>
  <br>
  <a href="https://rocm.docs.amd.com"><img alt="AMD GPUs" src="https://img.shields.io/badge/AMD-GPUs-ED1C24?logo=amd&logoColor=white"></a>
  <a href="https://k3s.io"><img alt="K3s" src="https://img.shields.io/badge/K3s-cluster-FFC61C?logo=k3s&logoColor=black"></a>
  <a href="https://kubernetes.io"><img alt="Kubernetes" src="https://img.shields.io/badge/Kubernetes-1.36%2B-326CE5?logo=kubernetes&logoColor=white"></a>
  <a href="https://helm.sh"><img alt="Helm" src="https://img.shields.io/badge/Helm-chart-0F1689?logo=helm&logoColor=white"></a>
</p>

<p align="center">
  <b>Core</b>
  <br>
  <a href="https://github.com/lemonade-sdk/lemonade"><img alt="Lemonade" src="https://img.shields.io/badge/Lemonade-server-FFD43B"></a>
  <a href="https://www.rust-lang.org"><img alt="Rust" src="https://img.shields.io/badge/Rust-gateway_and_CLI-000000?logo=rust&logoColor=white"></a>
</p>

<p align="center">
  <b>Engines, per model</b>
  <br>
  <a href="https://github.com/ggml-org/llama.cpp"><img alt="llama.cpp" src="https://img.shields.io/badge/llama.cpp-LLMs-555555"></a>
  <a href="https://github.com/vllm-project/vllm"><img alt="vLLM" src="https://img.shields.io/badge/vLLM-LLMs-30A2FF?logo=vllm&logoColor=white"></a>
  <a href="https://github.com/ggml-org/whisper.cpp"><img alt="whisper.cpp" src="https://img.shields.io/badge/whisper.cpp-transcription-555555"></a>
  <a href="https://huggingface.co/hexgrad/Kokoro-82M"><img alt="Kokoro" src="https://img.shields.io/badge/Kokoro-speech-555555"></a>
  <a href="https://github.com/leejet/stable-diffusion.cpp"><img alt="stable-diffusion.cpp" src="https://img.shields.io/badge/stable--diffusion.cpp-images-555555"></a>
</p>

<p align="center">
  <b>Add-ons</b>
  <br>
  <a href="https://agentgateway.dev"><img alt="agentgateway" src="https://img.shields.io/badge/agentgateway-shared_tools-555555"></a>
  <a href="https://www.envoyproxy.io"><img alt="Envoy" src="https://img.shields.io/badge/Envoy-shared_tools-AC6199?logo=envoyproxy&logoColor=white"></a>
  <a href="https://prometheus.io"><img alt="Prometheus" src="https://img.shields.io/badge/Prometheus-dashboard-E6522C?logo=prometheus&logoColor=white"></a>
  <a href="https://perses.dev"><img alt="Perses" src="https://img.shields.io/badge/Perses-dashboard-555555"></a>
</p>

## Works with

<p align="center">
  <a href="docs/playbooks/connect-apps.md#open-webui" title="Open WebUI"><img src="https://raw.githubusercontent.com/lemonade-sdk/marketplace/main/apps/open-webui/logo.png" alt="Open WebUI" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/blueprints/chat.md#what-librechat-needs" title="LibreChat"><img src="https://raw.githubusercontent.com/danny-avila/LibreChat/b3701195f68d16235f869d5ad83e0fd2b5adffb7/client/public/assets/logo.svg" alt="LibreChat" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/agents-with-coder.md#open-codex-or-claude-code" title="Claude Code"><img src="https://raw.githubusercontent.com/lemonade-sdk/marketplace/main/apps/claude-code/logo.png" alt="Claude Code" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/agents-with-coder.md" title="Coder"><img src="https://raw.githubusercontent.com/coder/coder/09ef654097039b8e9fff74a8d310d280c1899822/site/static/apple-touch-icon.png" alt="Coder" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/connect-apps.md#continue" title="Continue"><img src="https://raw.githubusercontent.com/continuedev/continue/5522c6f44ca0ac3528b37244818fbfa39b5af470/extensions/vscode/media/icon.png" alt="Continue" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/connect-apps.md#n8n" title="n8n"><img src="https://raw.githubusercontent.com/lemonade-sdk/marketplace/main/apps/n8n/logo.png" alt="n8n" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/blueprints/autogen-studio.md" title="AutoGen Studio"><img src="https://raw.githubusercontent.com/microsoft/autogen/8390985108cb1e3881f5f7297765758d8ad2540c/python/docs/src/_static/images/logo/logo.svg" alt="AutoGen Studio" width="60"></a>
</p>

Any app that speaks OpenAI's Chat Completions or Responses API, or Anthropic's Messages API, works with a key ([routes](docs/playbooks/models.md#what-lemonade-features-work-and-how-to-set-them)).

## Getting started

1. **Install** on [Linux](docs/playbooks/quickstart.md#on-linux) · [Windows](docs/playbooks/quickstart.md#on-windows) · [your own cluster](docs/playbooks/other-distributions.md)
2. **Add models** from the catalog: `l8s models catalog`, then `l8s models add Qwen3-0.6B-GGUF`
3. **Give alice a key, and say hello:** `l8s user add alice`, `l8s key create --user alice`, which saves it, then `l8s chat "Hello"`
4. **Connect apps:** `eval "$(l8s env)"`, or in PowerShell, `l8s env | Invoke-Expression`, for apps on your computer ([Say hello](docs/playbooks/quickstart.md#2-say-hello)), or `l8s connect` for apps in the cluster
5. **Grow:** `l8s node add host-2` on the first computer, then run the `l8s join` command it prints on the new host ([how](docs/playbooks/several-hosts.md#set-up-the-hosts))

The [Quickstart](docs/playbooks/quickstart.md) walks through each step, with what you should see.

## Supported platforms

| Host | Engines | Get `l8s` |
| --- | --- | --- |
| ![Linux x86-64](https://img.shields.io/badge/Linux-x86--64-FCC624?logo=linux&logoColor=black) | An AMD GPU, with Vulkan or ROCm, or the CPU | [Download](docs/playbooks/quickstart.md#on-linux) · [.deb · .rpm · Homebrew](docs/playbooks/quickstart.md#with-a-package-manager) |
| ![Linux Arm64](https://img.shields.io/badge/Linux-Arm64-FCC624?logo=linux&logoColor=black) | The CPU, for `llamacpp` models | [Download](docs/playbooks/quickstart.md#on-linux) · [.deb · .rpm · Homebrew](docs/playbooks/quickstart.md#with-a-package-manager) |
| ![Windows 11](https://img.shields.io/badge/Windows-11-0078D6) | The CPU, in Rancher Desktop, on x64 | [.exe](docs/playbooks/quickstart.md#on-windows) · [Scoop](docs/playbooks/quickstart.md#with-a-package-manager) |
| ![macOS](https://img.shields.io/badge/macOS-CLI_only-999999?logo=apple&logoColor=white) | None: it manages a cluster elsewhere | [Download](docs/playbooks/lemonade-on-kubernetes.md#verify-a-release) · [Homebrew](docs/playbooks/quickstart.md#with-a-package-manager) |

## Contributing

Bring questions and ideas to an issue or [Lemonade's Discord](https://discord.gg/Gw8EJc8fXw). [Good first issues](https://github.com/lemonade-sdk/lemonnetes/labels/good%20first%20issue) need no GPU. Start with [CONTRIBUTING.md](.github/CONTRIBUTING.md#run-it-from-a-clone), report vulnerabilities as [SECURITY.md](.github/SECURITY.md) says, and follow the [Code of Conduct](.github/CODE_OF_CONDUCT.md). [GOVERNANCE.md](.github/GOVERNANCE.md) says who decides.

## License

[Apache License 2.0](LICENSE). [THIRD-PARTY.md](THIRD-PARTY.md) lists the licenses of the third-party code and models a release ships or names.

<p align="center">
  <img alt="Capt. Lemon, the Lemonnetes captain, waving and steering a ship's wheel" title="Capt. Lemon" src="docs/assets/brand/mascot.svg" width="120">
  <br>
  <sub>Made with ❤️ for the open source community.</sub>
</p>
