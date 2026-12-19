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
  <a href="https://discord.gg/Gw8EJc8fXw">Discord</a>
</h3>

One private AI endpoint for a group: Lemonade's local models, with Kubernetes' controls and scale.

- **A research lab** shares one Strix Halo: each person gets a key, and a project's sensitive data runs only on engines of its own label.
- **A class** gives every student a key to the same models, and closes the keys when the term ends.
- **A small team** starts on one computer and adds Linux hosts as it grows, all behind one URL.

> [!WARNING]
> 🍋 **Fresh-squeezed prototype.** Lemonnetes is great for homelabs and experiments, but it isn't ready for production yet. Releases may change things; each release's notes say how to upgrade.

<!-- The demo GIF goes here. -->

**Lemonnetes** is said like the end of Kubernetes, and **l8s** is its short form, as k8s is for Kubernetes.

## What you get

<table>
<tr>
<td width="33%" valign="top"><b>🤖 Agents, self-hosted</b><br>Claude Code in Coder workspaces, a sandboxed code runner, and an allowlisted docs fetcher.</td>
<td width="33%" valign="top"><b>📊 A dashboard</b><br>Every host, engine, and request, in Prometheus and Perses.</td>
<td width="33%" valign="top"><b>🧩 12 blueprints</b><br>Chat, PDF to podcast, agentic RAG, translation, and more, each with a playbook CI runs.</td>
</tr>
</table>

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture.dark.svg">
  <img alt="alice's apps, with a key for research, and bob's browser, through Open WebUI and a Coder workspace holding a public key, reach the gateway on the K3s server. The gateway sends MCP calls to the tools and each request only to Lemonade engines of its key's exact label: the server's research and public engines, or host-2's public engine. Prometheus and Perses chart every host and the gateway." src="docs/assets/architecture.light.svg" width="720">
</picture>

What's Lemonnetes's own, and what you can swap or leave out:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/layers.dark.svg">
  <img alt="Lemonnetes's layers, from the bottom: hardware, with AMD GPUs and CPUs, and the NPU planned; Kubernetes, K3s or any Kubernetes 1.36 or 1.37, with AMD's device plugin or another, and DRA planned; engines, Lemonade in its slim image or its own, with replica engines such as Plasm coming; the core, which isn't swappable: the gateway, control, the custom resources, the l8s CLI, and the Helm chart; optional tools over MCP; and apps and agents, any client with a key, and optional Open WebUI, Coder, and blueprints. Beside them, optional Prometheus and Perses, or your own Prometheus." src="docs/assets/layers.light.svg" width="720">
</picture>

## Built on

<p align="center">
  <b>Runs on</b>
  <br>
  <a href="https://rocm.docs.amd.com"><img alt="AMD GPUs" src="https://img.shields.io/badge/AMD-GPUs-ED1C24?logo=amd&logoColor=white"></a>
  <a href="https://k3s.io"><img alt="K3s" src="https://img.shields.io/badge/K3s-cluster-FFC61C?logo=k3s&logoColor=black"></a>
  <a href="https://kubernetes.io"><img alt="Kubernetes" src="https://img.shields.io/badge/Kubernetes-1.36%2B-326CE5?logo=kubernetes&logoColor=white"></a>
  <a href="https://helm.sh"><img alt="Helm" src="https://img.shields.io/badge/Helm-chart-0F1689?logo=helm&logoColor=white"></a>
  <a href="https://www.debian.org"><img alt="Debian" src="https://img.shields.io/badge/Debian-slim_image-A81D33?logo=debian&logoColor=white"></a>
</p>

<p align="center">
  <b>Inside</b>
  <br>
  <a href="https://github.com/lemonade-sdk/lemonade"><img alt="Lemonade" src="https://img.shields.io/badge/Lemonade-engines-FFD43B"></a>
  <a href="https://github.com/ggml-org/llama.cpp"><img alt="llama.cpp" src="https://img.shields.io/badge/llama.cpp-engine-555555"></a>
  <a href="https://github.com/vllm-project/vllm"><img alt="vLLM" src="https://img.shields.io/badge/vLLM-engine-30A2FF?logo=vllm&logoColor=white"></a>
  <a href="https://github.com/ggml-org/whisper.cpp"><img alt="whisper.cpp" src="https://img.shields.io/badge/whisper.cpp-speech-555555"></a>
  <a href="https://www.rust-lang.org"><img alt="Rust" src="https://img.shields.io/badge/Rust-gateway_and_CLI-000000?logo=rust&logoColor=white"></a>
  <a href="https://agentgateway.dev"><img alt="agentgateway" src="https://img.shields.io/badge/agentgateway-MCP-555555"></a>
  <a href="https://www.envoyproxy.io"><img alt="Envoy" src="https://img.shields.io/badge/Envoy-proxy-AC6199?logo=envoyproxy&logoColor=white"></a>
  <a href="https://prometheus.io"><img alt="Prometheus" src="https://img.shields.io/badge/Prometheus-metrics-E6522C?logo=prometheus&logoColor=white"></a>
  <a href="https://perses.dev"><img alt="Perses" src="https://img.shields.io/badge/Perses-dashboard-555555"></a>
  <a href="https://docs.sigstore.dev/cosign/"><img alt="cosign" src="https://img.shields.io/badge/cosign-signing-555555"></a>
</p>

## Works with

<p align="center">
  <a href="docs/playbooks/connect-apps.md#open-webui" title="Open WebUI"><img src="https://raw.githubusercontent.com/lemonade-sdk/marketplace/main/apps/open-webui/logo.png" alt="Open WebUI" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/blueprints/chat.md#what-librechat-needs" title="LibreChat"><img src="https://raw.githubusercontent.com/danny-avila/LibreChat/b3701195f68d16235f869d5ad83e0fd2b5adffb7/client/public/assets/logo.svg" alt="LibreChat" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/agents-with-coder.md#open-claude-code" title="Claude Code"><img src="https://raw.githubusercontent.com/lemonade-sdk/marketplace/main/apps/claude-code/logo.png" alt="Claude Code" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/agents-with-coder.md" title="Coder"><img src="https://raw.githubusercontent.com/coder/coder/09ef654097039b8e9fff74a8d310d280c1899822/site/static/apple-touch-icon.png" alt="Coder" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/connect-apps.md#continue" title="Continue"><img src="https://raw.githubusercontent.com/continuedev/continue/5522c6f44ca0ac3528b37244818fbfa39b5af470/extensions/vscode/media/icon.png" alt="Continue" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/connect-apps.md#n8n" title="n8n"><img src="https://raw.githubusercontent.com/lemonade-sdk/marketplace/main/apps/n8n/logo.png" alt="n8n" width="60"></a>&nbsp;&nbsp;
  <a href="docs/playbooks/blueprints/autogen-studio.md" title="AutoGen Studio"><img src="https://raw.githubusercontent.com/microsoft/autogen/8390985108cb1e3881f5f7297765758d8ad2540c/python/docs/src/_static/images/logo/logo.svg" alt="AutoGen Studio" width="60"></a>
</p>

Other apps work too, with a key, through the routes the gateway serves: OpenAI's chat completions, Responses, embeddings, reranking, transcription, speech, and image generation, and Anthropic's Messages. It doesn't serve `/v1/completions`, which Continue's autocomplete needs, or image edits ([Connect apps](docs/playbooks/connect-apps.md)).

## Getting started

1. **Install** on [Linux](docs/playbooks/quickstart.md#on-linux) · [Windows](docs/playbooks/quickstart.md#on-windows) · [your own cluster](docs/playbooks/other-distributions.md)
2. **Add models** from the catalog: `l8s models catalog`, then `l8s models add Qwen3-0.6B-GGUF`. On Windows, a second model needs more than the 10 GB of WSL memory the [Quickstart](docs/playbooks/quickstart.md#on-windows) gives it, so skip this step there
3. **Give alice a key:** `l8s user add alice`, then `export L8S_KEY=$(l8s key create --user alice)`, or in PowerShell, `$env:L8S_KEY = l8s key create --user alice`
4. **Connect apps:** `eval "$(l8s env)"`, or in PowerShell, `l8s env | Invoke-Expression`, for apps on your computer ([Say hello](docs/playbooks/quickstart.md#2-say-hello)), or `l8s connect` for apps in the cluster
5. **Grow:** `l8s node add` on the first computer, then `l8s join` on the next ([how](docs/playbooks/several-hosts.md))

The [Quickstart](docs/playbooks/quickstart.md) walks through each step, with what you should see.

## Supported platforms

| Host | Engines |
| --- | --- |
| ![Linux x86-64](https://img.shields.io/badge/Linux-x86--64-FCC624?logo=linux&logoColor=black) | An AMD GPU, with Vulkan or ROCm, or the CPU |
| ![Linux Arm64](https://img.shields.io/badge/Linux-Arm64-FCC624?logo=linux&logoColor=black) | The CPU, for `llamacpp` models |
| ![Windows 11](https://img.shields.io/badge/Windows-11-0078D6) | The CPU, in Rancher Desktop, on x64 |
| ![macOS](https://img.shields.io/badge/macOS-CLI_only-999999?logo=apple&logoColor=white) | None: the CLI manages a cluster elsewhere |

[How it works](docs/design.md) · [How it compares](docs/compare.md) · [Roadmap](ROADMAP.md) · [Security](docs/security.md)

## Contributing

Bring questions and ideas to an issue or to the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw). [Issues labeled `good first issue`](https://github.com/lemonade-sdk/lemonnetes/labels/good%20first%20issue) need no GPU. [CONTRIBUTING.md](.github/CONTRIBUTING.md) shows how to [run it from a clone](.github/CONTRIBUTING.md#run-it-from-a-clone). Report vulnerabilities as [SECURITY.md](.github/SECURITY.md) says, and follow the [Code of Conduct](.github/CODE_OF_CONDUCT.md). [GOVERNANCE.md](.github/GOVERNANCE.md) says who maintains Lemonnetes and how decisions are made.

## License

Lemonnetes is licensed under the [Apache License 2.0](LICENSE). [THIRD-PARTY.md](THIRD-PARTY.md) lists the third-party code in what each release publishes, and the licenses of the models the docs use.

<p align="center">
  <img alt="Capt. Lemon, the Lemonnetes captain, waving and steering a ship's wheel" title="Capt. Lemon" src="docs/assets/brand/mascot.svg" width="120">
  <br>
  <sub>Made with ❤️ for the open source community.</sub>
</p>
