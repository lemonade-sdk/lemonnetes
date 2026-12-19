# How Lemonnetes compares

Other ways to serve local models to a group, from each project's own docs. A dash marks what we didn't find there.

| | Lemonnetes | Lemonade on its own | Ollama with Open WebUI | vLLM with LiteLLM | Lemonade Nexus |
| --- | --- | --- | --- | --- | --- |
| **Keys** | One per person, with a label and expiry | Two per server: regular and admin | Open WebUI: one per account; Ollama: none | LiteLLM: per person or team, with budgets | An Ed25519 identity per server and client |
| **Who may use which model** | Only engines of exactly the key's label | — | Open WebUI: models shared with groups or people | LiteLLM: a model list per key | — |
| **Several machines, one URL** | Hosts join one cluster; the gateway spreads requests | — | Open WebUI: several Ollama servers, picked at random | vLLM: data parallel; LiteLLM: load balancing | An encrypted peer-to-peer mesh, with relays |
| **Hardware** | Lemonade's; tested on AMD GPUs and CPUs | CPU, Vulkan, ROCm, CUDA, Metal, and NPU | NVIDIA, AMD with ROCm, Apple's Metal, and Vulkan | NVIDIA, AMD with ROCm, Intel, Apple Silicon, and CPUs | Linux servers; clients on desktop and mobile |
| **Agents and tools** | Claude Code workspaces; sandboxed MCP tools per label | `lemonade launch claude`; models as MCP tools | `ollama launch`; Open WebUI's tools and MCP | LiteLLM: an MCP gateway per key; vLLM: tool calling | — |

## Related projects

- [Lemonade Nexus](https://github.com/lemonade-sdk/lemonade-nexus): lemonade-sdk's self-hosted mesh VPN; Lemonnetes joins machines into one Kubernetes cluster instead.
- [Spur](https://github.com/ROCm/spur): ROCm's Slurm-compatible job scheduler in Rust; Lemonnetes serves models through Kubernetes, not jobs.
- [llm-d](https://github.com/llm-d/llm-d): a CNCF sandbox stack routing requests across vLLM and SGLang replicas; Lemonnetes runs Lemonade's engines.
- [E2B](https://github.com/e2b-dev/E2B): sandboxes for AI-generated code, in its cloud or yours; a layer below Lemonnetes's tools.
- [agent-sandbox](https://github.com/kubernetes-sigs/agent-sandbox): Kubernetes SIG Apps' isolated pods for agents, which Lemonnetes's code runner uses.
- [LLMKube](https://github.com/defilantech/LLMKube): a Kubernetes operator deploying local models, Macs included; Lemonnetes adds a key per person and engines per label.
- [Darkbloom](https://docs.darkbloom.dev): Eigen Labs' paid network, where owners' Macs serve paying users through a coordinator that sees each request in plaintext; Lemonnetes serves a team's own machines, with no third party in the request path.
