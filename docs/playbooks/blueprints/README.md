# Run AMD's solution blueprints

[AMD's solution blueprints](https://github.com/amd-enterprise-ai/solution-blueprints) are Helm charts of AI apps, such as agents that draft patient emails or write reports. Each starts its own model server, unless you point it at an existing one. Pointed at Lemonnetes, a blueprint's app calls models through the gateway, with a person's key. The playbooks here were checked at the repository's commit `e2126f78c665c4fe9715a153b92ff795023e2c76`, or `bb233d0cc997c3da39fd8f5d1263103f2140c466` where a playbook says so, with the charts and images AMD published from it.

Each blueprint but one is AMD's own Helm chart, outside this repository. Its folder in [deploy/blueprints](../../../deploy/blueprints) renders that chart with kustomize, with Lemonnetes's values and patches, so `kubectl` installs it, and installs it again after a change, with nothing to undo by hand. The deskside secure agent gateway, which AMD ships without a chart, has a folder of its own manifests. `l8s` sets up only what Lemonnetes owns: the namespace's key, certificate, and network rules. None of this is part of a Lemonnetes install: a cluster gets it only when someone follows a blueprint's playbook. Each playbook checks the chart's SHA-256 before it unpacks it. That check is the chart's only pin: kustomize doesn't compare a `helmCharts` entry's version with the chart it finds.

## What Lemonnetes hosts, and what it doesn't

- **The models:** each request goes through the gateway, with the key's person and tags, to the engines for those tags, as an app's does.
- **Not the blueprint's own pods:** its app, its web page, and any database run as its chart sets them up. They're outside the containment Lemonnetes gives its agents, unless the namespace gets the protections `l8s connect` sets up: no root and no internet. Your data, such as patient records, stays in those pods. Read a blueprint's code before you give it data.
- **One key for everyone:** the app's requests carry one key, so everyone who uses it acts as the key's person, at its tags. Install one copy per person, or per group that may share a key, each in its own namespace.

## Set up a namespace

You need the `l8s` CLI, `kubectl`, Helm, and a clone of the repository at the release's tag. The chart's admission policy, which gives pods the gateway's certificate, needs Kubernetes 1.36 or later.

A blueprint's playbook names its namespace in `ns`, or `$ns` in PowerShell. Then, in the same shell, give blueprints' pods restricted Pod Security's settings, connect the namespace for bob, and let only its own pods reach it. The lines run in either shell:

```bash
kubectl apply -f deploy/blueprints/restricted-defaults.yaml
l8s connect "$ns" --user bob
kubectl label namespace "$ns" l8s.lemonade-server.ai/blueprint=true
kubectl -n "$ns" apply -f deploy/blueprints/network-policy.yaml
```

- **[restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml)** is an admission policy for the whole cluster, so applying it needs a cluster admin, once. In a namespace labeled `l8s.lemonade-server.ai/blueprint=true`, it gives each new pod what restricted Pod Security requires where the pod sets nothing: no root, user and group 1000, the runtime's default seccomp profile, no privilege escalation, and no capabilities. No blueprint's chart has settings for these. A setting a pod makes stays its own, so a pod that asks for root is still refused. A pod that needs root to start still fails, and its playbook says what replaces that need.
- **`l8s connect`** makes the namespace, with restricted Pod Security, the gateway's certificate in each new pod, a NetworkPolicy that lets its pods reach only cluster DNS, the gateway, and each other, and bob's key in the `l8s-key` Secret. [Apps in the cluster](../connect-apps.md#apps-in-the-cluster) says what each part does, and how to replace the key. For tags, add `--label`. For a blueprint that needs the internet, add `--internet`, which takes no `--label`.
- **The certificate,** through `SSL_CERT_FILE` and its kin, reaches Python, curl, and Node, so blueprints need no CA setting of their own, and none has one.
- **[network-policy.yaml](../../../deploy/blueprints/network-policy.yaml)** lets only the namespace's own pods reach its pods, since blueprints' apps have no sign-in. A port-forward bypasses it.
- **Volumes** come from the storage class `local-path`, which K3s and Rancher Desktop have. On another distribution, make a class of that name from your default one, as CI does on kind, whose class `standard` runs the same provisioner:

  ```bash
  kubectl get storageclass standard -o json | jq '{apiVersion, kind, metadata: {name: "local-path"}, provisioner, reclaimPolicy, volumeBindingMode}' | kubectl apply -f -
  ```

- **amd64 nodes:** AMD's blueprint images, like Lemonade's, are built for amd64 alone, so the pods of each of AMD's blueprints run only on amd64 nodes, through [amd64](../../../deploy/blueprints/amd64/kustomization.yaml).

## Point a blueprint at the gateway

A blueprint's chart starts its own model server with AMD's `aimchart-llm` chart, under an alias, usually `llm`. Its folder sets these values under that alias:

- **`existingService`:** the blueprint's setting for using an existing model server instead of starting its own. It's `http://127.0.0.1:13309`, the key sidecar in the app's own pod.
- **`apiKey`:** a placeholder, `l8s-key-sidecar`. The sidecar replaces whatever key a request carries with bob's.
- **`model`:** a model from the install's `models`. Without it, many blueprints take the first one `/v1/models` lists.

**The key sidecar,** [deploy/blueprints/key-sidecar](../../../deploy/blueprints/key-sidecar), runs Envoy beside the app in each pod that calls models, listening only on the pod's own `127.0.0.1`. It's the only container in the pod that mounts the `l8s-key` Secret. For each request, it puts the key in `Authorization`, and sends the request to the gateway over TLS, checking the gateway's certificate. So:

- **The app never holds the key,** in its environment or in the files and databases it writes.
- **Requests the blueprint sends without a key,** such as its init containers' waits for `/v1/models`, get one. A wait for `/health` goes to the gateway's `/readyz`.
- **A replaced key** needs no restart: Envoy reads the Secret's file again when Kubernetes updates it. On kind, the sidecar sent the new key 64 seconds after `l8s key rotate`. Until then, requests got 401, since `rotate` closes the old key at once.
- **The app can still use the key,** through the sidecar, for anything bob's key allows.

## Choose a model

The gateway serves the models the install declares, to the engines for each key's tags. Blueprints' own defaults, such as Llama 3.3 70B, aren't in the [catalog](../models.md#declare-models). Each blueprint's playbook names the catalog models that suit it. A model that thinks before it answers, such as Qwen3.6-35B-A3B, which the demo and the agents playbook use, can run out of a blueprint's token or time limits, as it did in [preventative healthcare](preventative-healthcare.md#models).

## Memory and speed

- **Blueprints at one tag share its engines,** with each other and with people's chats and agents. A blueprint adds no GPU memory unless it needs a model or tags no engine serves.
- **Each further engine of Qwen3.6-35B-A3B** takes about 25 to 28 GiB of GPU memory, by its `ctxSize` and slots. [Size engines](../models.md#size-engines) has the rest.
- **An engine runs 4 requests at once,** `engineParallel`, and holds 32 more waiting. A request that waits 300 seconds for a slot, `gateway.slotWaitSeconds`, gets 429 `engine_busy`. A blueprint that sends many at once waits its turn behind the others at its tags, and they behind it.

## Build a blueprint's image

Some blueprints run an image you build: AMD's, or the Python image its chart names, with what the chart installs at every start installed ahead, pinned by hash, and fixes for the vulnerabilities a scan finds. Lemonnetes doesn't publish these images, since they hold Debian's packages, under the GPL among others, whose sources a published image would have to offer. Such a playbook builds its image from the Dockerfile in the blueprint's folder, with each base image named by digest, and checks that the build made the same image, byte for byte, as the one the playbook was checked with.

- **You need** Docker with Buildx and its containerd image store, which the build's `type=oci` output needs. Docker 29.1.3 built the checked images. In PowerShell, `$env:SOURCE_DATE_EPOCH = "0"` comes before the same build line.
- **The build** writes `l8s-bp-<name>.tar` in the clone. Delete it once it's loaded. Docker keeps the base images and its build cache, which `docker builder prune` frees.
- **A digest that differs** means a different Dockerfile, lock, or BuildKit. Don't load it.
- **The images are for amd64,** as AMD's are.

Then load the archive into the cluster. The blueprint names its image by tag, with `imagePullPolicy: Never`, so Kubernetes never pulls it, and a node without it shows `ErrImageNeverPull`. On kind:

```bash
kind load image-archive l8s-bp-<name>.tar --name <cluster>
```

On K3s, on each host that may run the blueprint's pods:

```bash
sudo k3s ctr images import l8s-bp-<name>.tar
```

Loading on Rancher Desktop hasn't been checked.

## The blueprints

Preventative healthcare, AI report generator, MRI analysis, financial stock intelligence, agentic RAG, agentic testing, agentic translation, AutoGen Studio, the deskside secure agent gateway, the clinical diagnostic assistant, and chat's LibreChat run in CI on each pull request, on kind on the CPU, and PDF to podcast each night, since its podcast takes longer. CI runs each playbook's steps in bash, then in PowerShell 7 on Linux; Windows PowerShell 5.1 hasn't run them. The first four also ran on Strix Halo hosts' GPUs, as their playbooks' Measured sections say; the others haven't run on a GPU yet. The status of blueprints without a playbook comes from reading their charts and code at the same commit. Those in progress have playbooks on the way. No blueprint's chart has settings for what restricted Pod Security needs, and several wait for a model without the key, so each runs with [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) and the key sidecar.

| Blueprint | Status | Why | Playbook |
| --- | --- | --- | --- |
| agentic-rag | Works, with its folder | Its embeddings and model lookups send no key, which the key sidecar adds; it takes the first model `/v1/models` lists as its embedding model, which the sidecar's per-model path names; Qwen3-Embedding-0.6B embeds in place of multilingual-e5 | [Agentic RAG](agentic-rag.md) |
| agentic-testing | Works, with its folder and an image you build | Its browser reaches the internet, so it's connected with `--internet`, at the empty label, and it needs a `ctxSize` of 32,768. Small models report passes the log doesn't show | [Agentic testing](agentic-testing.md) |
| agentic-translation | Works, with its folder and an image you build | Text only: its speech input, Qwen3-ASR, has no Lemonade recipe, so it stays off | [Agentic translation](agentic-translation.md) |
| ai-report-generator | Works, with its folder | Without a Tavily key, it writes from its bundled sources, with no internet. Its liveness probe restarts it during a long model call | [AI report generator](ai-report-generator.md) |
| autogen-studio | Works, with its folder and an image you build | No sign-in, so one install per person, and code the model writes runs in its pod, contained but not sandboxed | [AutoGen Studio](autogen-studio.md) |
| clinical-diagnostic-assistant | Works, with its folder | Gemma-3-4b-it stands in for MedGemma, which needs a Hugging Face token and a GPU, and hasn't run. Its NER and embedding services download their models once, with the internet, which then closes | [Clinical diagnostic assistant](clinical-diagnostic-assistant.md) |
| continuedev-assistant | In progress | Autocomplete needs `/v1/completions`, which the gateway doesn't serve | — |
| deskside-secure-agent-gateway | Works, with its folder and an image you build | Local tier only: its router and cloud escalation stay off. Claude Code runs in the pod, and its commands in AXIS's sandbox. Its audit's user is asserted, not authenticated | [Deskside secure agent gateway](deskside-secure-agent-gateway.md) |
| financial-stock-intelligence | Works, with its folder and an image you build | Reads Yahoo Finance, so its pod needs the internet, at the empty label | [Financial stock intelligence](financial-stock-intelligence.md) |
| fintech-fraud-detection | In progress | Graph and XGBoost models on GPUs of its own, with no LLM | — |
| fintech-kyc-onboarding | Out of scope as packaged | Its back end always requests a GPU and runs `rocminfo` | — |
| llm-chat | Works, with its folder | Two chat apps call the gateway in place of its own model server: Open WebUI, for one key, and LibreChat, for several people, each with their own key | [Chat in the browser](chat.md) |
| llm-router | Needs a blueprint change | Its classifier embeds without a key, its one classifier key sends every tag's prompts to one engine, and it drops tools, `response_format`, and images | — |
| med-assist | Should work with settings | Needs a Whisper model and its own UDP LoadBalancer, takes the first model `/v1/models` lists, and waits for the model without the key | — |
| mri-analysis | Works, with its folder | Its report gets 2,048 tokens, which Qwen3.6-35B-A3B's thinking uses up, so Gemma-3-4b-it reads the scans | [MRI analysis](mri-analysis.md) |
| pdf-to-podcast | Works, with its folder and an image you build | Kokoro's voices in place of Qwen3-TTS's, which has no Lemonade recipe, and a `ctxSize` of 16,384. Its models for reading PDFs download once, with the internet, which then closes | [PDF to podcast](pdf-to-podcast.md) |
| preventative-healthcare | Works, with its folder | Waits for the model without the key, and its liveness probe restarts it mid-campaign | [Preventative healthcare](preventative-healthcare.md) |
| protein-prediction | Out of scope | OpenFold3 on an MI300X, with no LLM | — |
| retail-assistant | In progress | CLIP image embeddings, which the gateway doesn't serve | — |
| telecom-assistant | Should work with settings | Needs Whisper and Kokoro models, gpt-oss-20b in place of its large default, gpt-oss-120b, and waits without the key | — |
| video-intelligence | Out of scope | GPU pods of its own, CLIP, and embeddings without a key | — |

## Patient data

Lemonnetes is a prototype, not meant for real patient data yet. The table maps what it does to HIPAA's technical safeguards, [45 CFR 164.312](https://www.law.cornell.edu/cfr/text/45/164.312), and what you'd add. It claims no compliance: HIPAA also needs administrative and physical safeguards, and business associate agreements, which no software provides.

| Safeguard | What Lemonnetes does | What you add |
| --- | --- | --- |
| Access control, (a) | A key per person, and a label that keeps a tag's data on its own engines; Secrets encrypted in K3s's datastore (`--secrets-encryption`), with the key on the same disk | The blueprints' apps have no sign-in, so install one per person, reached through a port-forward on that person's Kubernetes credentials. Encrypt the disk that holds `/var/lib/rancher/k3s/storage` with LUKS, since local-path volumes aren't encrypted. In Open WebUI, shorten `JWT_EXPIRES_IN` from its 4 weeks |
| Audit controls, (b) | A content-free audit line per gateway decision; the API server's audit log, kept 30 days in at most 10 files of 100 MB | Ship both off the host, and keep them as long as your policy says. Treat pod logs as patient data: the clinical orchestrator logs what it finds in each note |
| Integrity, (c) | Charts checked by SHA-256, and images pinned by digest, or built from the repository and checked by digest; restricted Pod Security through admission policies | Back up volumes off the host. Velero's file-system backup skips `hostPath` volumes, which local-path makes unless its `defaultVolumeType` is `local` |
| Person or entity authentication, (d) | Keys stored only as SHA-256 hashes, and issued only by `l8s:operators` | The apps authenticate no one, as under (a) |
| Transmission security, (e) | TLS to the gateway, from the key sidecar too; WireGuard between hosts; NetworkPolicies that let a blueprint's pods reach only DNS, the gateway, and each other; no `--internet` once a namespace is set up | TLS in front of an app's page for anyone not on the host |

The order matters. A blueprint that downloads its models as it starts, such as the clinical diagnostic assistant, gets them with `--internet` first, before any patient data enters its namespace; `l8s connect` refuses `--internet` with `--label`, so that step holds only a public key. Then seal the namespace, as the playbook's next step does, and only then bring in patient data, at a tag.

Telemetry: Lemonade's pod removes Lemonade's telemetry settings at each start, since its offline mode doesn't stop telemetry export ([issue 9](https://github.com/lemonade-sdk/lemonnetes/issues/9)), and reaches no network. An app's pods reach only DNS, the gateway, and each other, but a browser that loads its page isn't limited, so check each app's own telemetry before patient data reaches it.

## Remove a blueprint

Close its key, and delete the namespace, with everything the install made in it:

```bash
kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
kubectl delete namespace "$ns"
```
