# How Lemonnetes compares

Other ways to serve local models to a group, from each project's docs. A section skips a project where we found nothing.

## Keys

- **Lemonnetes:** one per person, with a label and expiry.
- **Lemonade on its own:** regular and admin, per server.
- **Ollama with Open WebUI:** Open WebUI, one per account; Ollama, none.
- **vLLM with LiteLLM:** LiteLLM, per person or team, with budgets.
- **Lemonade Nexus:** an Ed25519 identity per server and client.

## Model access

- **Lemonnetes:** only engines of exactly the key's label.
- **Ollama with Open WebUI:** Open WebUI, models shared with groups or people.
- **vLLM with LiteLLM:** LiteLLM, a model list per key.

## Several machines, one URL

- **Lemonnetes:** hosts join one cluster; the gateway spreads requests.
- **Ollama with Open WebUI:** Open WebUI, Ollama servers picked at random.
- **vLLM with LiteLLM:** vLLM, data parallel; LiteLLM, load balancing.
- **Lemonade Nexus:** an encrypted peer-to-peer mesh, with relays.

## Hardware

- **Lemonnetes:** Lemonade's; tested on AMD GPUs and CPUs.
- **Lemonade on its own:** CPU, Vulkan, ROCm, CUDA, Metal, and NPU.
- **Ollama with Open WebUI:** NVIDIA, AMD with ROCm, Apple's Metal, and Vulkan.
- **vLLM with LiteLLM:** NVIDIA, AMD with ROCm, Intel, Apple Silicon, and CPUs.
- **Lemonade Nexus:** Linux servers; clients on desktop and mobile.

## Agents and tools

- **Lemonnetes:** Claude Code workspaces; sandboxed MCP tools per label.
- **Lemonade on its own:** `lemonade launch claude`; models as MCP tools.
- **Ollama with Open WebUI:** `ollama launch`; Open WebUI's tools and MCP.
- **vLLM with LiteLLM:** LiteLLM, an MCP gateway per key; vLLM, tool calling.

## Related projects

- **[Lemonade Nexus](https://github.com/lemonade-sdk/lemonade-nexus):** lemonade-sdk's self-hosted mesh VPN. Lemonnetes joins machines into one cluster.
- **[Spur](https://github.com/ROCm/spur):** ROCm's Slurm-compatible job scheduler in Rust. Lemonnetes serves models, not jobs.
- **[llm-d](https://github.com/llm-d/llm-d):** a CNCF sandbox stack routing requests across vLLM and SGLang replicas. Lemonnetes runs Lemonade's engines.
- **[E2B](https://github.com/e2b-dev/E2B):** sandboxes for AI-generated code, in its cloud or yours; a layer below Lemonnetes's tools.
- **[agent-sandbox](https://github.com/kubernetes-sigs/agent-sandbox):** Kubernetes SIG Apps' isolated pods for agents, which Lemonnetes's code runner uses.
- **[LLMKube](https://github.com/defilantech/LLMKube):** a Kubernetes operator deploying local models, Macs included. Lemonnetes adds a key per person and engines per label.
- **[Darkbloom](https://docs.darkbloom.dev):** Eigen Labs' paid network, where owners' Macs serve paying users through a coordinator that sees each request in plaintext. Lemonnetes serves a team's own machines, with no third party between.
