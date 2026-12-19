<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/brand/wordmark.dark.svg">
    <img alt="Lemonnetes" src="docs/assets/brand/wordmark.light.svg" width="440">
  </picture>
</h1>

<h3 align="center">Refreshingly orchestrated local AI</h3>

<p align="center">
  <a href="https://github.com/lemonade-sdk/lemonnetes/actions/workflows/check.yml"><img alt="Check" src="https://github.com/lemonade-sdk/lemonnetes/actions/workflows/check.yml/badge.svg?branch=main&event=push"></a>
  <a href="https://github.com/lemonade-sdk/lemonnetes/releases"><img alt="Release" src="https://img.shields.io/github/v/release/lemonade-sdk/lemonnetes?include_prereleases"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/github/license/lemonade-sdk/lemonnetes"></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/lemonade-sdk/lemonnetes"><img alt="OpenSSF Scorecard" src="https://api.scorecard.dev/projects/github.com/lemonade-sdk/lemonnetes/badge"></a>
</p>

> [!WARNING]
> Lemonnetes is a prototype: for homelabs and trying out, not for production. Expect breaking changes between releases.

One private AI endpoint for your team: Lemonade's easy local models, with Kubernetes' controls and scale. It's for a group sharing AI on its own computers, such as a family, a class, a lab, or a team at work.

- **A key per person,** over HTTPS, that apps for OpenAI's and Anthropic's APIs already accept.
- **Data kept apart by label:** a key labeled, say, `research` reaches only engines of exactly that label, which share no process or cache with another label's engines, and on an AMD GPU never read their leftover GPU scratch memory.
- **One URL, from one host to several:** start on one Linux or Windows computer, and join more Linux hosts as you grow; the gateway spreads the load.
- **Agents and tools, self-hosted:** Claude Code in Coder workspaces, a sandboxed code runner, and an allowlisted docs fetcher.
- **A dashboard** of every host, engine, and request.

Its engines are Lemonade's. On a Strix Halo's GPU, Qwen3-30B-A3B writes 80 tokens a second, one request at a time ([measured](docs/findings.md#on-a-strix-halos-gpu-with-the-engine-alone-qwen3-4b-decodes-at-7019-toks-and-qwen3-30b-a3b-at-8000-toks-after-a-2k-token-prompt-after-a-16k-token-prompt-the-first-token-takes-16157-s-and-19974-s)).

With 62.5 GiB for its GPU, a Strix Halo fits 7 engines of Qwen3-4B-Instruct-2507, or 3 of Qwen3-30B-A3B-Instruct-2507, at 8,192 tokens and 4 slots each, by the chart's [memory check](docs/playbooks/models.md#size-engines).

<!-- A terminal capture: l8s install through the first reply, recorded headless on the release's build. -->

## How it fits together

```mermaid
flowchart LR
  apps["Apps"] -->|"a key per person"| gateway["Gateway"]
  webui["Open WebUI"] --> gateway
  workspaces["Agents' workspaces"] --> gateway
  gateway --> tools["Tools"]
  gateway -->|"exact label"| lemonade["Lemonade engines"]
  lemonade --> gpu["GPU"]
```

[design.md](docs/design.md#what-the-first-release-does) has the full picture.

<!-- A dashboard screenshot, recorded headless on the release's build. -->

**Lemonnetes** is said like the end of Kubernetes, and **l8s** is its short form, as k8s is for Kubernetes.

## Getting started for…

<details>
<summary>People new to computing or AI</summary>

An **AI model** is a program that answers questions and writes text in plain language, like the chat assistants on the web. Those run on a company's computers. [Lemonade](https://github.com/lemonade-sdk/lemonade), free software from AMD, runs models on your own computer instead.

Lemonnetes lets a group of people, such as a family, a class, or a team at work, share that computer, or several. Each person gets a **key**, a long secret that works like a password, and every app reaches the models at one web address, its **URL**. A **GPU**, the graphics chip, runs models fast; without one, they run more slowly on the **CPU**, the computer's main chip. Underneath is **Kubernetes**, free software that starts programs, restarts them when they stop, and spreads them across computers. You don't need to know it to try Lemonnetes.

To start, open a **terminal**, the window where you type commands: on Ubuntu, press Ctrl+Alt+T, and on Windows, open PowerShell from the Start menu. Then follow [Try it](#try-it), and [Your first hour](docs/playbooks/first-hour.md), step by step. Try it names a few tools: `curl` downloads files, Helm installs software into Kubernetes, K3s is a small Kubernetes, and `sudo` runs a command as the computer's administrator, asking for your password. `alice` is an example person. No question is too basic for the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw).
</details>

<details>
<summary>A homelab</summary>

One Linux box with an AMD GPU is enough: `l8s install` sets up K3s, a small Kubernetes, AMD's GPU device plugin, which hands the GPU to Lemonade, and Lemonnetes. [Your first hour](docs/playbooks/first-hour.md) walks through it.

- **What fits:** each engine, one model loaded for one set of data tags, keeps a full copy of the model in the GPU's memory (VRAM), plus its KV cache, the model's working memory for the requests it holds. For your GPU, `l8s models catalog` lists the memory an engine of each catalog model takes, and [Size engines](docs/playbooks/models.md#size-engines) explains it.
- **Chat in the browser:** [Open WebUI](docs/playbooks/connect-apps.md#open-webui) runs in the cluster, where it reaches the gateway, and nothing outside the cluster. Back up its volume, which holds its accounts and chats. Models download again.
- **From other computers:** apps must use an address the gateway's certificate names, such as the host's own, or a Tailscale name you add to `tls.dnsNames` ([Give each person a key](docs/playbooks/lemonade-on-kubernetes.md#give-each-person-a-key)).
- **Reboots and updates:** K3s and Lemonnetes start again with the box, but a port-forward doesn't. To update, put a newer release's `l8s` on your PATH, and run `l8s install` again: a newer CLI installs its own release's chart.
- **When something's wrong:** `l8s status` names the problems it recognizes, each with its fix, and [Troubleshooting](docs/playbooks/troubleshooting.md) covers more. `l8s uninstall` removes Lemonnetes and the K3s that `l8s install` installed ([Uninstall](docs/playbooks/lemonade-on-kubernetes.md#uninstall)).
- **Proxmox:** a VM with its GPU passed through isn't tested.

</details>

<details>
<summary>Lemonade users</summary>

Lemonnetes runs the same Lemonade server behind a gateway on port 13308, so a Lemonade already on the host keeps its 13305. By default it runs Lemonnetes's slim build of Lemonade's image: the same `lemond` without the compiler, for amd64 and arm64, 67 MB compressed against 268, with 15 HIGH or CRITICAL vulnerability IDs against 586 (Trivy 0.76.2, 2026-12-16; [why](docs/design.md#lemonades-image)). A pod with a vLLM engine, and every pod with `slim: false`, runs Lemonade's own image. Each person gets a key, and each set of data tags gets engines of its own, which share no process and no prompt cache with another's. Lemonade's pod reaches nothing, so in place of `lemonade pull`, `l8s models add` declares models from the chart's catalog, the list of models Lemonnetes knows how to download and check, and downloads them. [How it compares with Lemonade on its own](docs/playbooks/lemonade-on-kubernetes.md#how-it-compares-with-lemonade-on-its-own) shows the rest.
</details>

<details>
<summary>Kubernetes users</summary>

Lemonnetes is a Helm chart, `oci://ghcr.io/lemonade-sdk/charts/lemonnetes`, for Kubernetes 1.36 to 1.37, with a gateway and a CLI in Rust. People and keys are custom resources, Users and Sessions, and an admission policy lets only the `l8s:operators` group create Sessions. The chart's NetworkPolicy lets only the gateway reach Lemonade's pod, and lets the pod reach nothing. The images and charts are signed with cosign ([verify](docs/playbooks/lemonade-on-kubernetes.md#verify-a-release)). `l8s install --no-k3s` installs on the cluster your kubeconfig reaches; [Run it on other distributions](docs/playbooks/other-distributions.md) covers load balancers and installing as a namespace admin, and [design.md](docs/design.md) covers the rest.
</details>

<details>
<summary>App builders</summary>

Any app that speaks OpenAI's chat completions or Responses API, or Anthropic's Messages API, needs four things: the gateway's URL, a key from `l8s key create`, a model name, and the gateway's certificate. For an app outside the cluster, `l8s env` prints all but the model name. For an app in the cluster, `l8s connect` sets up its namespace, with a key in a Secret, the certificate in every new pod, and a NetworkPolicy that lets its pods reach only the gateway, cluster DNS, and each other. A key's model list shows only the models its tags may use. [Connect apps](docs/playbooks/connect-apps.md) has the steps.
</details>

<details>
<summary>Contributors</summary>

[Issues labeled `good first issue`](https://github.com/lemonade-sdk/lemonnetes/labels/good%20first%20issue) need no GPU, and each has a note on where to start, how to check the result, and whom to ask. Tell us what you run it on in the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw). [Your first pull request](.github/CONTRIBUTING.md#your-first-pull-request) walks through one, from a fork to a merge.
</details>

## Try it

Lemonnetes runs on Linux and Windows, tested in CI on the CPU on every pull request. See the [requirements](docs/playbooks/lemonade-on-kubernetes.md#requirements). Behind a corporate proxy, set `HTTPS_PROXY` and `NO_PROXY` first, as [that section](docs/playbooks/lemonade-on-kubernetes.md#behind-a-corporate-proxy) says.

**Try it on a CPU, no GPU needed:** on Linux, add `--cpu` to `l8s install`; on Windows, engines always run on the CPU. The CLI itself runs on Linux, macOS, and Windows, on x86-64 or Arm; on a Mac, it manages a cluster elsewhere with `l8s install --no-k3s` and its other commands. `l8s install` sets up K3s for you; on a cluster of your own, Lemonnetes needs Kubernetes 1.36 or later, whose MutatingAdmissionPolicy, stable from 1.36, sets up apps' namespaces and agents' workspaces.

**On Linux on x86-64, or on Arm with `--cpu`,** you need `sudo`, `curl`, Helm 3.14.0 or later, and WireGuard in the kernel, as in Linux 5.6 and later. Without Helm, download its release for your computer's architecture, check its SHA-256, and install it, which asks for your password:

```bash
arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o helm.tar.gz https://get.helm.sh/helm-v4.3.3-linux-$arch.tar.gz
case $arch in amd64) sum=6cdf79e68da335e67f615c89c9ff090ff4733dbfef5ee8fd5f93ffbdd7460656 ;; arm64) sum=4df87b2eb63600185b960efb3eb16524e4cc50a0165555943639fae4ca462637 ;; esac
echo "$sum  helm.tar.gz" | sha256sum -c
tar -xzf helm.tar.gz --strip-components=1 linux-$arch/helm
sudo install helm /usr/local/bin/
```

Put the CLI for your computer's architecture where the terminal finds it, on your PATH, and install K3s, AMD's GPU device plugin, and Lemonnetes. Without an AMD GPU, add `--cpu`:

```bash
arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-$arch
sudo install l8s /usr/local/bin/
l8s install --model Qwen3-4B-Instruct-2507-GGUF
```

Like any Kubernetes node, the computer then reboots about 10 s after a kernel panic or oops. On one that others share, add `--no-panic-reboot`, so it hangs instead ([why](docs/security.md#the-clusters-own-hardening)).

A package manager can install the `l8s` CLI in place of the lines before `l8s install`: on Debian or Ubuntu, `curl -fsSLO --retry 5 --retry-all-errors --connect-timeout 20 https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64.deb && sudo apt install ./l8s-linux-amd64.deb`; or on Fedora, `sudo dnf install https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64.rpm`. The packages also come for arm64, as the `arm64` files, for an Arm computer, which runs Lemonade only with `--cpu`, as the [requirements](docs/playbooks/lemonade-on-kubernetes.md#requirements) say, or manages a cluster elsewhere. The packages also install `l8s`'s completions for bash, zsh, and fish, and its manual page, `man l8s`.

Give alice a key, load the gateway's URL and certificate, and say hello. curl reads the key on its input, so it stays out of the process list other people on the computer see:

```bash
l8s user add alice
export L8S_KEY=$(l8s key create --user alice)
eval "$(l8s env)"
echo '{"model": "Qwen3-4B-Instruct-2507-GGUF", "messages": [{"role": "user", "content": "Hello"}]}' > hello.json
printf 'Authorization: Bearer %s\n' "$OPENAI_API_KEY" | curl --cacert "$L8S_CA" "$OPENAI_BASE_URL/chat/completions" -H @- -H "Content-Type: application/json" -d @hello.json
```

**On Windows,** you need an x64 computer with 16 GB of memory, and [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/), which brings Helm. Engines run on the CPU. Rancher Desktop's Kubernetes runs in WSL, which gets half the computer's memory, and the install asks it for 7,826 MiB. So with 16 GB, first give WSL 10 GB: put `memory=10GB` under `[wsl2]` in `%UserProfile%\.wslconfig`, and run `wsl --shutdown`. With too little, `l8s install` says so while it waits. The CLI goes on your PATH with no admin rights, and `l8s install` starts its Kubernetes:

```powershell
$bin = "$env:LOCALAPPDATA\Programs\l8s"
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --create-dirs -o "$bin\l8s.exe" https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-windows-amd64.exe
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$bin", "User")
$env:Path += ";$bin"
l8s install --model Qwen3-4B-Instruct-2507-GGUF
```

For Tab to complete `l8s`'s commands and flags, run `l8s completions powershell | Out-String | Invoke-Expression`. In your profile, the file `$PROFILE` names, it loads in each new PowerShell once the execution policy allows scripts, as after `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`: a Windows client's default, Restricted, runs no profile.

Windows PowerShell drops double quotes in a program's arguments, so the request goes in a file, and curl.exe reads the key from the environment:

```powershell
l8s user add alice
$env:L8S_KEY = l8s key create --user alice
l8s env | Invoke-Expression
Set-Content hello.json '{"model": "Qwen3-4B-Instruct-2507-GGUF", "messages": [{"role": "user", "content": "Hello"}]}'
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA --variable '%OPENAI_API_KEY' --expand-header 'Authorization: Bearer {{OPENAI_API_KEY}}' "$env:OPENAI_BASE_URL/chat/completions" -H "Content-Type: application/json" --data-binary "@hello.json"
```

A request sent before the model finishes loading waits for it. Any OpenAI-compatible app works with the same URL, key, and certificate. The default engine holds 16,384 tokens, pieces of words, a request on a GPU, or 32,768 or 65,536 for a model whose memory allows, and 4,096 on the CPU. [Host agents with Coder](docs/playbooks/agents-with-coder.md) sets up engines for agents. [Verify the release](docs/playbooks/lemonade-on-kubernetes.md#verify-a-release) to check your download.

**Package managers** install `l8s` from this repository, and update it with each release:

- With Homebrew, on a Mac or Linux: `brew tap lemonade-sdk/lemonnetes https://github.com/lemonade-sdk/lemonnetes`, then `brew install lemonade-sdk/lemonnetes/l8s`, which also installs its completions and `man l8s`.
- With Scoop, on Windows: `scoop bucket add lemonnetes https://github.com/lemonade-sdk/lemonnetes`, then `scoop install lemonnetes/l8s`.
- With krew, on Linux, as `kubectl l8s`: `kubectl krew index add lemonnetes https://github.com/lemonade-sdk/lemonnetes`, then `kubectl krew install lemonnetes/l8s`.

## How it compares

How Lemonnetes compares with other ways to serve local models to a group. Other projects' cells come from their own docs; a dash marks what we didn't find there.

| | Lemonnetes | Lemonade on its own | Ollama with Open WebUI | vLLM with LiteLLM | Lemonade Nexus |
| --- | --- | --- | --- | --- | --- |
| **Keys** | One per person, with a label and expiry | Two per server: regular and admin | Open WebUI: one per account; Ollama: none | LiteLLM: per person or team, with budgets | An Ed25519 identity per server and client |
| **Who may use which model** | Only engines of exactly the key's label | — | Open WebUI: models shared with groups or people | LiteLLM: a model list per key | — |
| **Several machines, one URL** | Hosts join one cluster; the gateway spreads requests | — | Open WebUI: several Ollama servers, picked at random | vLLM: data parallel; LiteLLM: load balancing | An encrypted peer-to-peer mesh, with relays |
| **Hardware** | Lemonade's; tested on AMD GPUs and CPUs | CPU, Vulkan, ROCm, CUDA, Metal, and NPU | NVIDIA, AMD with ROCm, Apple's Metal, and Vulkan | NVIDIA, AMD with ROCm, Intel, Apple Silicon, and CPUs | Linux servers; clients on desktop and mobile |
| **Agents and tools** | Claude Code workspaces; sandboxed MCP tools per label | `lemonade launch claude`; models as MCP tools | `ollama launch`; Open WebUI's tools and MCP | LiteLLM: an MCP gateway per key; vLLM: tool calling | — |

Related projects:

- [Lemonade Nexus](https://github.com/lemonade-sdk/lemonade-nexus): lemonade-sdk's self-hosted mesh VPN; Lemonnetes joins machines into one Kubernetes cluster instead.
- [Spur](https://github.com/ROCm/spur): ROCm's Slurm-compatible job scheduler in Rust; Lemonnetes serves models through Kubernetes, not jobs.
- [llm-d](https://github.com/llm-d/llm-d): a CNCF sandbox stack routing requests across vLLM and SGLang replicas; Lemonnetes runs Lemonade's engines.
- [E2B](https://github.com/e2b-dev/E2B): sandboxes for AI-generated code, in its cloud or yours; a layer below Lemonnetes's tools.
- [agent-sandbox](https://github.com/kubernetes-sigs/agent-sandbox): Kubernetes SIG Apps' isolated pods for agents, which Lemonnetes's code runner uses.
- [LLMKube](https://github.com/defilantech/LLMKube): a Kubernetes operator deploying local models, Macs included; Lemonnetes adds a key per person and engines per label.
- [Darkbloom](https://docs.darkbloom.dev): Eigen Labs' paid network, where owners' Macs (and, in a demo, Ryzen AI Halos) serve paying users through Darkbloom's coordinator, which sees each request in plaintext; Lemonnetes serves a team's own machines, with no third party in the request path.

## Learn more

- [Your first hour](docs/playbooks/first-hour.md): one computer, from the install to two people sharing models.
- [Run the demo](docs/playbooks/run-the-demo.md): a chat that reads documentation, Claude Code fixing an issue, and the dashboard, on several hosts.
- Playbooks: [Run Lemonade on Kubernetes](docs/playbooks/lemonade-on-kubernetes.md), [Host agents with Coder](docs/playbooks/agents-with-coder.md), [Connect apps](docs/playbooks/connect-apps.md), [Run AMD's solution blueprints](docs/playbooks/blueprints/README.md), and [Watch the hosts on a dashboard](docs/playbooks/dashboards.md).
- [How it works, and why](docs/design.md), with the [findings](docs/findings.md) behind it.
- [Security](docs/security.md): how Lemonnetes keeps people's data apart, and the risks it doesn't close.
- [Roadmap](ROADMAP.md): what comes after the first release.

## Contributing

Bring questions and ideas to an issue or to the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw). [CONTRIBUTING.md](.github/CONTRIBUTING.md) shows how to [run it from a clone](.github/CONTRIBUTING.md#run-it-from-a-clone). Report vulnerabilities as [SECURITY.md](.github/SECURITY.md) says, and follow the [Code of Conduct](.github/CODE_OF_CONDUCT.md). [GOVERNANCE.md](.github/GOVERNANCE.md) says who maintains Lemonnetes and how decisions are made.

## License

Lemonnetes is licensed under the [Apache License 2.0](LICENSE).

[THIRD-PARTY.md](THIRD-PARTY.md) lists the third-party code in what each release publishes, and the licenses of the models the docs use.

<p align="center">
  <img alt="Capt. Lemon, the Lemonnetes captain, waving and steering a ship's wheel" title="Capt. Lemon" src="docs/assets/brand/mascot.svg" width="120">
  <br>
  <sub>Made with ❤️ for the open source community.</sub>
</p>
