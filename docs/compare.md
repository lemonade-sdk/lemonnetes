# How Lemonnetes compares

Other ways to serve local models to a group, from each project's own docs. Where those docs didn't say, we leave it out.

## Lemonnetes

- **Keys:** one per person, with a label and expiry.
- **Access:** a key reaches only engines of exactly its label.
- **Machines:** hosts join one cluster, and the gateway spreads requests.
- **Hardware:** Lemonade's; tested on AMD GPUs and CPUs.
- **Agents:** Claude Code workspaces, and sandboxed MCP tools per label.

## Lemonade on its own

- **Keys:** two per server, regular and admin.
- **Hardware:** CPU, Vulkan, ROCm, CUDA, Metal, and NPU.
- **Agents:** `lemonade launch claude`, and models as MCP tools.

## Ollama with Open WebUI

- **Keys:** one per Open WebUI account; Ollama takes none.
- **Access:** Open WebUI shares models with groups or people.
- **Machines:** Open WebUI picks one of several Ollama servers at random.
- **Hardware:** NVIDIA, AMD with ROCm, Apple's Metal, and Vulkan.
- **Agents:** `ollama launch`, and Open WebUI's tools and MCP.

## vLLM with LiteLLM

- **Keys:** LiteLLM's, per person or team, with budgets.
- **Access:** LiteLLM's model list per key.
- **Machines:** vLLM's data parallelism, and LiteLLM's load balancing.
- **Hardware:** NVIDIA, AMD with ROCm, Intel, Apple Silicon, and CPUs.
- **Agents:** LiteLLM's MCP gateway per key, and vLLM's tool calling.

## Lemonade Nexus

[Lemonade Nexus](https://github.com/lemonade-sdk/lemonade-nexus) is lemonade-sdk's self-hosted mesh VPN; Lemonnetes joins machines into one Kubernetes cluster instead.

- **Keys:** an Ed25519 identity per server and client.
- **Machines:** an encrypted peer-to-peer mesh, with relays.
- **Hardware:** Linux servers, with clients on desktop and mobile.

## Related projects

- [Spur](https://github.com/ROCm/spur): ROCm's Slurm-compatible job scheduler in Rust; Lemonnetes serves models through Kubernetes, not jobs.
- [llm-d](https://github.com/llm-d/llm-d): a CNCF sandbox stack routing requests across vLLM and SGLang replicas; Lemonnetes runs Lemonade's engines.
- [E2B](https://github.com/e2b-dev/E2B): sandboxes for AI-generated code, in its cloud or yours; a layer below Lemonnetes's tools.
- [agent-sandbox](https://github.com/kubernetes-sigs/agent-sandbox): Kubernetes SIG Apps' isolated pods for agents, which Lemonnetes's code runner uses.
- [LLMKube](https://github.com/defilantech/LLMKube): a Kubernetes operator deploying local models, Macs included; Lemonnetes adds a key per person and engines per label.
- [Darkbloom](https://docs.darkbloom.dev): Eigen Labs' paid network, where owners' Macs serve paying users through a coordinator that sees each request in plaintext; Lemonnetes serves a team's own machines, with no third party in the request path.
