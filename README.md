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
- **Data kept apart by label:** give a key a label, such as `research`, and its conversations run only on engines of exactly that label, which share no process and no cache with another label's.
- **One URL, from one host to several:** start on one Linux or Windows computer, and join more Linux hosts as you grow; the gateway spreads the load.
- **Agents and tools, self-hosted:** Claude Code in Coder workspaces, a sandboxed code runner, and an allowlisted docs fetcher.
- **A dashboard** of every host, engine, and request.

Its engines are Lemonade's: on a Strix Halo's GPU, with the engine alone, Qwen3-30B-A3B writes 80.00 tokens a second after a 1,995-token prompt ([findings](docs/findings.md#on-a-strix-halos-gpu-with-the-engine-alone-qwen3-4b-decodes-at-7019-toks-and-qwen3-30b-a3b-at-8000-toks-after-a-2k-token-prompt-after-a-16k-token-prompt-the-first-token-takes-16157-s-and-19974-s)). With 62.5 GiB for its GPU, a Strix Halo fits 7 engines of Qwen3-4B-Instruct-2507, or 3 of Qwen3-30B-A3B-Instruct-2507, at a `ctxSize`, the tokens one request may hold, of 8,192, and 4 slots each, as the chart's [memory check](docs/playbooks/models.md#size-engines) counts them.

<!-- A terminal capture: l8s install through the first reply, recorded headless on the release's build. -->

## How it fits together

```mermaid
flowchart TB
  clients["Apps on people's computers: curl, the OpenAI SDKs, Goose, Continue, Claude Code"]
  browsers["People's browsers"]
  subgraph host["A host, or several in one K3s cluster"]
    gateway["Gateway, with control in its process"]
    lemonade["Lemonade: an engine per label and model, each its own process"]
    openwebui["Open WebUI: a chat app per person, reaching only the gateway"]
    tools["Tools through /mcp: agentgateway, the code runner, and the docs fetcher"]
    coder["Coder's control plane and PostgreSQL"]
    workspaces["Workspaces: a restricted pod per person, reaching only the gateway and Coder"]
  end
  clients -->|"HTTPS on 13308, a key per person"| gateway
  openwebui -->|"HTTPS on 13308, a person's key"| gateway
  workspaces -->|"HTTPS on 13308, the person's key"| gateway
  gateway -->|"/mcp"| tools
  browsers --> openwebui
  gateway -->|"exact label"| lemonade
  workspaces -->|"Coder's workspace agent connects out"| coder
  browsers --> coder
  lemonade --- gpu["GPU"]
```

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
- **Proxmox:** a VM with its GPU passed through isn't tested.

</details>

<details>
<summary>Lemonade users</summary>

Lemonnetes runs the same Lemonade server, in Lemonade's own image, behind a gateway on port 13308, so a Lemonade already on the host keeps its 13305. Each person gets a key, and each set of data tags gets engines of its own, which share no process and no prompt cache with another's. Lemonade's pod reaches nothing, so in place of `lemonade pull`, `l8s models add` declares models from the chart's catalog, the list of models Lemonnetes knows how to download and check, and downloads them. [How it compares with Lemonade on its own](docs/playbooks/lemonade-on-kubernetes.md#how-it-compares-with-lemonade-on-its-own) shows the rest.
</details>

<details>
<summary>Kubernetes users</summary>

Lemonnetes is a Helm chart, `oci://ghcr.io/lemonade-sdk/charts/lemonnetes`, for Kubernetes 1.36 to 1.37, with a gateway and a CLI in Rust. People and keys are custom resources, Users and Sessions, and an admission policy lets only the `l8s:operators` group create Sessions. The chart's NetworkPolicy lets only the gateway reach Lemonade's pod, and lets the pod reach nothing. `l8s install --no-k3s` installs on the cluster your kubeconfig reaches; [Run it on other distributions](docs/playbooks/other-distributions.md) covers load balancers and installing as a namespace admin, and [design.md](docs/design.md) covers the rest.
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

**On Linux on x86-64,** the one architecture Lemonade's image has, you need `sudo`, `curl`, Helm 3.14.0 or later, and WireGuard in the kernel, as in Linux 5.6 and later. Without Helm, download its release, check its SHA-256, and install it, which asks for your password:

```bash
curl -fsSL -o helm.tar.gz https://get.helm.sh/helm-v4.3.3-linux-amd64.tar.gz
echo "6cdf79e68da335e67f615c89c9ff090ff4733dbfef5ee8fd5f93ffbdd7460656  helm.tar.gz" | sha256sum -c
tar -xzf helm.tar.gz --strip-components=1 linux-amd64/helm
sudo install helm /usr/local/bin/
```

Put the CLI where the terminal finds it, on your PATH, and install K3s, AMD's GPU device plugin, and Lemonnetes. Without an AMD GPU, add `--cpu`:

```bash
curl -fsSL -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64
sudo install l8s /usr/local/bin/
l8s install --model Qwen3-4B-Instruct-2507-GGUF
```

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
curl.exe -fsSL --create-dirs -o "$bin\l8s.exe" https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-windows-amd64.exe
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$bin", "User")
$env:Path += ";$bin"
l8s install --model Qwen3-4B-Instruct-2507-GGUF
```

Windows PowerShell drops double quotes in a program's arguments, so the request goes in a file, and curl.exe reads the key from the environment:

```powershell
l8s user add alice
$env:L8S_KEY = l8s key create --user alice
l8s env | Invoke-Expression
Set-Content hello.json '{"model": "Qwen3-4B-Instruct-2507-GGUF", "messages": [{"role": "user", "content": "Hello"}]}'
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA --variable '%OPENAI_API_KEY' --expand-header 'Authorization: Bearer {{OPENAI_API_KEY}}' "$env:OPENAI_BASE_URL/chat/completions" -H "Content-Type: application/json" --data-binary "@hello.json"
```

A request sent before the model finishes loading waits for it. Any OpenAI-compatible app works with the same URL, key, and certificate. The default engine holds 16,384 tokens, pieces of words, a request on a GPU, or 32,768 or 65,536 for a model whose memory allows, and 4,096 on the CPU. [Host agents with Coder](docs/playbooks/agents-with-coder.md) sets up engines for agents. [Verify the release](docs/playbooks/lemonade-on-kubernetes.md#verify-a-release) to check your download.

## How it compares

Other projects' cells come from their own docs; a dash marks what we didn't find there. [Lemonade Nexus](https://github.com/lemonade-sdk/lemonade-nexus), also from lemonade-sdk, is a self-hosted mesh VPN that connects machines over an encrypted private network; Lemonnetes joins machines into one Kubernetes cluster that places engines and issues keys. [Spur](https://github.com/ROCm/spur), from ROCm, is a job scheduler in Rust, compatible with Slurm's CLI, REST API, and C FFI, with WireGuard mesh networking and GPU-first scheduling, and a binary per component; where Lemonnetes uses Kubernetes, through K3s, to place engines and issue keys, Spur schedules jobs, as Slurm does. [llm-d](https://github.com/llm-d/llm-d), a CNCF sandbox project, is a Kubernetes-native distributed inference serving stack that sits above model servers such as vLLM and SGLang and routes requests across their replicas by prefix cache and load; Lemonnetes runs Lemonade's engines instead, behind a gateway that gives each person a key and each set of data tags engines of its own. Sandbox projects sit a layer below: [E2B](https://github.com/e2b-dev/E2B) runs AI-generated code in isolated sandboxes in its cloud, or on infrastructure you deploy with Terraform, and [agent-sandbox](https://github.com/kubernetes-sigs/agent-sandbox), a Kubernetes SIG Apps project that Lemonnetes's code runner uses, manages isolated pods and leaves isolation to runtimes such as gVisor or Kata Containers. [LLMKube](https://github.com/defilantech/LLMKube), an Apache-2.0 Kubernetes operator with a pre-1.0 API, deploys local models on NVIDIA, AMD, Intel, and Apple Silicon hosts from one spec, running a Mac's as native processes that its Metal Agent registers with the cluster behind an ordinary Service; Lemonnetes runs on Linux and Windows hosts, and adds a key per person and engines per set of data tags.

| | Lemonnetes | Lemonade on its own | Ollama with Open WebUI | vLLM with LiteLLM | Lemonade Nexus |
| --- | --- | --- | --- | --- | --- |
| **Keys** | One per person, with a label and an expiry | Two for the whole server: a regular key and an admin key | Open WebUI: one per account, acting as that person; Ollama's local API takes none | LiteLLM: virtual keys per person or team, with budgets and expiry; vLLM: server-wide keys | An Ed25519 identity for every server and client, with passkeys |
| **Who may use which model** | A key reaches only the engines of exactly its label | — | Open WebUI: private models shared with chosen groups or people | LiteLLM: each key's list of models | — |
| **Several machines, one URL** | Hosts join one cluster, and the gateway spreads requests | — | Open WebUI: several Ollama servers, one picked at random per request | vLLM: data parallel across nodes behind one entry point; LiteLLM: load balancing across a model's deployments | An encrypted mesh between machines, peer to peer, with relays |
| **Hardware** | Lemonade's; tested on AMD GPUs, with Vulkan or ROCm, and the CPU | llama.cpp on the CPU, Vulkan, ROCm, CUDA, and Metal; FastFlowLM on the NPU | NVIDIA, AMD with ROCm, Apple's Metal, and Vulkan | NVIDIA, AMD with ROCm, Intel, Apple Silicon, and CPUs | A packaged Linux server, with AMD SEV-SNP for its top tier; clients on desktops, iOS, and Android |
| **Agents and tools** | A Coder workspace per person, running Claude Code under managed settings, reaching only the gateway and Coder; MCP tools at the key's label, each code run in a new sandbox with no network, and internet tools for public keys only | `lemonade launch claude` runs Claude Code on your computer; `/mcp` offers Lemonade's models as tools, behind the server's key when one is set | Ollama: `ollama launch` runs Claude Code, Codex, and others on your computer; Open WebUI: tools and MCP, with workspace tools running in its own server unless its Tool Sandbox is on, and a container per person only through its enterprise Terminals | LiteLLM: an MCP gateway, with servers allowed by key, team, or organization; vLLM: tool calling | — |

## Learn more

- [Your first hour](docs/playbooks/first-hour.md): one computer, from the install to two people sharing models.
- [Run the demo](docs/playbooks/run-the-demo.md): a chat that reads documentation, Claude Code fixing an issue, and the dashboard, on several hosts.
- Playbooks: [Run Lemonade on Kubernetes](docs/playbooks/lemonade-on-kubernetes.md), [Host agents with Coder](docs/playbooks/agents-with-coder.md), [Connect apps](docs/playbooks/connect-apps.md), and [Watch the hosts on a dashboard](docs/playbooks/dashboards.md).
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
