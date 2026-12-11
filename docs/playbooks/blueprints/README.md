# Run AMD's solution blueprints

[AMD's solution blueprints](https://github.com/amd-enterprise-ai/solution-blueprints) are Helm charts of AI apps, such as agents that draft patient emails or write reports. Each starts its own model server, unless you point it at an existing one. Pointed at Lemonnetes, a blueprint's app calls models through the gateway, with a person's key. The playbooks here were checked at the repository's commit `e2126f78c665c4fe9715a153b92ff795023e2c76`, with the charts and images AMD published from it.

Each blueprint is AMD's own Helm chart, outside this repository, so its playbook installs it with Helm as AMD ships it, and patches its resources with `kubectl`. `l8s` sets up only what Lemonnetes owns: the namespace's key, certificate, and network rules.

## What Lemonnetes hosts, and what it doesn't

- **The models:** each request goes through the gateway, with the key's person and tags, to the engines for those tags, as an app's does.
- **Not the blueprint's own pods:** its app, its web page, and any database run as its chart sets them up. They're outside the containment Lemonnetes gives its agents, unless the namespace gets the protections `l8s connect` sets up: no root and no internet. Your data, such as patient records, stays in those pods. Read a blueprint's code before you give it data.
- **One key for everyone:** the app sends one key, so everyone who uses it acts as the key's person, at its tags. Install one copy per person, or per group that may share a key, each in its own namespace.

## Set up a namespace

You need the `l8s` CLI, `kubectl`, and a clone of the repository at the release's tag. The chart's admission policy, which gives pods the gateway's certificate, needs Kubernetes 1.36 or later.

A blueprint's playbook names its namespace in `ns`, or `$ns` in PowerShell. Then, in the same shell, connect the namespace for bob, and let only its own pods reach it. The lines run in either shell:

```bash
l8s connect "$ns" --user bob
kubectl -n "$ns" apply -f deploy/blueprints/network-policy.yaml
```

- **`l8s connect`** makes the namespace, with restricted Pod Security, the gateway's certificate in each new pod, a NetworkPolicy that lets its pods reach only cluster DNS, the gateway, and each other, and bob's key in the `l8s-key` Secret. [Apps in the cluster](../connect-apps.md#apps-in-the-cluster) says what each part does, and how to replace the key. For tags, add `--label`. For a blueprint that needs the internet, such as to download models, add `--internet`.
- **The certificate,** through `SSL_CERT_FILE` and its kin, reaches Python, curl, and Node, so blueprints need no CA setting of their own, and none has one.
- **[network-policy.yaml](../../../deploy/blueprints/network-policy.yaml)** lets only the namespace's own pods reach its pods, since blueprints' apps have no sign-in. A port-forward bypasses it.
- **No blueprint's chart** has settings for what restricted Pod Security needs, so each playbook patches them in.

## Point a blueprint at the gateway

A blueprint's chart starts its own model server with AMD's `aimchart-llm` chart, under an alias, usually `llm`. Set these values under that alias:

- **`existingService`:** the blueprint's setting for using an existing model server instead of starting its own. Set it to the gateway's address in the cluster, `https://lemonade.lemonade.svc:13308` for the release `lemonade` in the namespace `lemonade`: the `OPENAI_BASE_URL` that `l8s connect` prints, without `/v1`, which the chart adds.
- **`apiKeySecretRef`:** `{name: l8s-key, key: key}`, the Secret `l8s connect` wrote.
- **`model`:** a model from the install's `models`. Without it, many blueprints take the first one `/v1/models` lists.

## Choose a model

The gateway serves the models the install declares, to the engines for each key's tags. Blueprints' own defaults, such as Llama 3.3 70B, aren't in the [catalog](../models.md#declare-models). Each blueprint's playbook names the catalog models that suit it. A model that thinks before it answers, such as Qwen3.6-35B-A3B, which the demo and the agents playbook use, can run out of a blueprint's token or time limits, as it did in [preventative healthcare](preventative-healthcare.md#models).

## Memory and speed

- **Blueprints at one tag share its engines,** with each other and with people's chats and agents. A blueprint adds no GPU memory unless it needs a model or tags no engine serves.
- **Each further engine of Qwen3.6-35B-A3B** takes about 25 to 28 GiB of GPU memory, by its `ctxSize` and slots. [Size engines](../models.md#size-engines) has the rest.
- **An engine runs 4 requests at once,** `engineParallel`, and holds 32 more waiting. A request that waits 300 seconds for a slot, `gateway.slotWaitSeconds`, gets 429 `engine_busy`. A blueprint that sends many at once waits its turn behind the others at its tags, and they behind it.

## The blueprints

Each blueprint with a playbook ran on Lemonnetes, on Strix Halo hosts, and runs every night in CI, on kind on the CPU. The others' status comes from reading their charts and code at the same commit. Those in progress have playbooks on the way. No blueprint's chart has settings for what restricted Pod Security needs, so each needs a patch like preventative healthcare's. So do the init containers that wait for a model without the key, where the table says so.

| Blueprint | Status | Why | Playbook |
| --- | --- | --- | --- |
| agentic-rag | In progress | Its embeddings and `/v1/models` requests send no key, and its init containers wait for `/health`, which the gateway doesn't serve | — |
| agentic-testing | In progress | Needs a larger `ctxSize`, and its Playwright browser reaches the internet | — |
| agentic-translation | In progress | Chat only: its optional speech recognition, Qwen3-ASR, has no Lemonade recipe | — |
| ai-report-generator | Works with settings and a patch | Without a Tavily key, it writes from its bundled sources, with no internet. Its liveness probe restarts it during a long model call | [AI report generator](ai-report-generator.md) |
| autogen-studio | In progress | One key for everyone who uses the studio, and code the model writes runs in its pod, outside a sandbox | — |
| clinical-diagnostic-assistant | In progress | MedGemma isn't in the catalog, so declare it, and its NER and SapBERT pods download models from Hugging Face | — |
| continuedev-assistant | In progress | Autocomplete needs `/v1/completions`, which the gateway doesn't serve | — |
| financial-stock-intelligence | Works with settings and a patch | Installs its packages from PyPI as it starts and reads Yahoo Finance, so its pod needs the internet, at the empty label. Runs as root otherwise | [Financial stock intelligence](financial-stock-intelligence.md) |
| fintech-fraud-detection | In progress | Graph and XGBoost models on GPUs of its own, with no LLM | — |
| fintech-kyc-onboarding | Out of scope as packaged | Its back end always requests a GPU and runs `rocminfo` | — |
| llm-chat | Should work with settings | It's Open WebUI, which [Connect apps](../connect-apps.md#open-webui) sets up | — |
| llm-router | Needs a blueprint change | Its classifier embeds without a key, its one classifier key sends every tag's prompts to one engine, and it drops tools, `response_format`, and images | — |
| med-assist | Should work with settings | Needs a Whisper model and its own UDP LoadBalancer, takes the first model `/v1/models` lists, and waits for the model without the key | — |
| mri-analysis | Works with settings and a patch | Its report gets 2,048 tokens, which Qwen3.6-35B-A3B's thinking uses up, so Gemma-3-4b-it reads the scans | [MRI analysis](mri-analysis.md) |
| pdf-to-podcast | In progress | Its voices are Qwen3-TTS's, which has no Lemonade recipe, so it needs Kokoro's in their place, and a larger `ctxSize`. It waits for speech without the key | — |
| preventative-healthcare | Works with settings and a patch | Waits for the model without the key, and its liveness probe restarts it mid-campaign | [Preventative healthcare](preventative-healthcare.md) |
| protein-prediction | Out of scope | OpenFold3 on an MI300X, with no LLM | — |
| retail-assistant | In progress | CLIP image embeddings, which the gateway doesn't serve | — |
| telecom-assistant | Should work with settings | Needs Whisper and Kokoro models, gpt-oss-20b in place of its large default, gpt-oss-120b, and waits without the key | — |
| video-intelligence | Out of scope | GPU pods of its own, CLIP, and embeddings without a key | — |

## Remove a blueprint

After the blueprint's own uninstall, close its key, and delete the namespace:

```bash
kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
kubectl delete namespace "$ns"
```
