# Run AMD's solution blueprints

[AMD's solution blueprints](https://github.com/amd-enterprise-ai/solution-blueprints) are ready-made AI apps, from document Q&A to a podcast maker. On Lemonnetes, each one runs in a namespace of its own and calls your models through the gateway, with one person's key. Pick one below, set up its namespace, and follow its playbook.

The playbooks were checked at AMD's commit `e2126f78c665c4fe9715a153b92ff795023e2c76`, or `bb233d0cc997c3da39fd8f5d1263103f2140c466` where a playbook says so, with the charts and images AMD published from it.

## The blueprints

Each uses Qwen3-VL-8B-Instruct unless it says otherwise:

- **[Agentic RAG](agentic-rag.md)** answers questions from your documents, citing the passages it used, with Qwen3-Embedding-0.6B too.
- **[Agentic testing](agentic-testing.md)** tests a website from plain-language scenarios, and writes a pytest module. It needs the internet, and an image you build.
- **[Agentic translation](agentic-translation.md)** translates text with three agents that check each other. It needs an image you build.
- **[AI report generator](ai-report-generator.md)** writes a technical report, with citations.
- **[AutoGen Studio](autogen-studio.md)** builds teams of agents in the browser, and runs them. It needs an image you build.
- **[Chat in the browser](chat.md)** is Open WebUI for one key, or LibreChat for several people, each with their own key, on any of the install's models.
- **[Clinical diagnostic assistant](clinical-diagnostic-assistant.md)** proposes ranked diagnoses from a clinical note, with the evidence for each, on MedGemma 4B, Unsloth's quantization, on the CPU, or its 27B on a GPU, which hasn't run. Google's terms apply. It needs the internet once, and images you build.
- **[Deskside secure agent gateway](deskside-secure-agent-gateway.md)** runs Claude Code with each command in a sandbox, and audits every call, on Qwen3-Coder-30B-A3B-Instruct. It needs an image you build.
- **[Financial stock intelligence](financial-stock-intelligence.md)** writes a report on a stock from Yahoo Finance, and answers questions about it. It needs the internet, and an image you build.
- **[MRI analysis](mri-analysis.md)** drafts a report on an MRI scan.
- **[PDF to podcast](pdf-to-podcast.md)** turns a PDF into a podcast with two hosts, with kokoro-v1 for speech. It needs the internet once, and an image you build.
- **[Preventative healthcare](preventative-healthcare.md)** drafts emails that invite patients to a screening.

Each playbook says what other models work. CI runs every playbook's steps as written, on kind on the CPU, in bash and then in PowerShell 7 on Linux: MRI analysis, agentic RAG, AutoGen Studio, and chat's LibreChat on each pull request, and the other eight each night. Windows PowerShell 5.1 hasn't run them. A few also ran on Strix Halo GPUs, as their playbooks say.

AMD's other blueprints have no playbook yet. From reading their charts and code at the same commit:

- **In progress:** continuedev-assistant, whose autocomplete needs `/v1/completions`, which the gateway doesn't serve; fintech-fraud-detection, with graph and XGBoost models on GPUs of its own, and no LLM; and retail-assistant, with CLIP image embeddings, which the gateway doesn't serve.
- **Should work with settings:** med-assist, which needs a Whisper model and its own UDP LoadBalancer, takes the first model `/v1/models` lists, and waits for the model without the key; and telecom-assistant, which needs Whisper and Kokoro models, gpt-oss-20b in place of its large default, gpt-oss-120b, and waits without the key.
- **Needs a blueprint change:** llm-router, whose classifier embeds without a key, whose one classifier key sends every tag's prompts to one engine, and which drops tools, `response_format`, and images.
- **Out of scope:** fintech-kyc-onboarding as packaged, whose back end always requests a GPU and runs `rocminfo`; protein-prediction, OpenFold3 on an MI300X, with no LLM; and video-intelligence, with GPU pods of its own, CLIP, and embeddings without a key.

## What Lemonnetes hosts, and what it doesn't

- **The models:** every request goes through the gateway, with the key's person and tags, to the engines for those tags.
- **Not the blueprint's own pods:** its app, web page, and any database run as its chart sets them up, and your data, such as patient records, stays there. Read a blueprint's code before you give it data.
- **One key for everyone:** everyone who uses an app acts as its key's person, at its tags. Install one copy per person, or per group that may share a key, each in its own namespace.
- **Mostly no sign-in:** anyone who reaches most apps' ports uses them as the key's person.

Each blueprint's folder in [deploy/blueprints](../../../deploy/blueprints) renders AMD's Helm chart with kustomize, with Lemonnetes's values and patches, or, for the deskside secure agent gateway, holds its own manifests. None of this is part of a Lemonnetes install.

## Set up a namespace

Every playbook starts here: you make the blueprint's namespace, give it bob's key, and lock its network down. You need the `l8s` CLI, `kubectl`, Helm 3.17.0 or later, which pulls charts by digest, `jq`, and a clone of the repository at the release's tag, with every step run from its root. The chart's admission policy, which gives pods the gateway's certificate, needs Kubernetes 1.36 or later.

The playbook's first step names the namespace in `ns`, or `$ns` in PowerShell. Then, in the same shell, run these lines, which work in either shell:

```bash
kubectl apply -f deploy/blueprints/restricted-defaults.yaml
l8s connect "$ns" --user bob
kubectl label namespace "$ns" l8s.lemonade-server.ai/blueprint=true
kubectl -n "$ns" apply -f deploy/blueprints/network-policy.yaml
```

- **[restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml)** is a cluster-wide admission policy, so a cluster admin applies it, once. No blueprint's chart sets what restricted Pod Security requires, so in a namespace with the `blueprint=true` label, the policy fills in what a pod leaves unset: no root, user and group 1000, the runtime's default seccomp profile, no privilege escalation, and no capabilities. A pod that asks for root is still refused.
- **`l8s connect`** makes the namespace, with restricted Pod Security, the gateway's certificate in each new pod, bob's key in the `l8s-key` Secret, and a NetworkPolicy that lets its pods reach only cluster DNS, the gateway, and each other. For tags, add `--label`. For the internet, add `--internet`, which takes no `--label`. [Apps in the cluster](../connect-apps.md#apps-in-the-cluster) explains each part. The certificate reaches Python, curl, and Node through `SSL_CERT_FILE` and its kin.
- **[network-policy.yaml](../../../deploy/blueprints/network-policy.yaml)** lets only the namespace's own pods reach its pods. A port-forward bypasses it.
- **Volumes** come from the storage class `local-path`, which K3s and Rancher Desktop have. On another distribution, make a class of that name from your default one, as CI does on kind, whose class `standard` runs the same provisioner:

  ```bash
  kubectl get storageclass standard -o json | jq '{apiVersion, kind, metadata: {name: "local-path"}, provisioner, reclaimPolicy, volumeBindingMode}' | kubectl apply -f -
  ```

- **amd64 nodes:** AMD's images, like Lemonade's, are built for amd64 alone, so [amd64](../../../deploy/blueprints/amd64/kustomization.yaml) keeps each blueprint's pods on amd64 nodes.

The playbook's next steps download AMD's chart and install it:

- **The digest is the chart's only pin,** since kustomize doesn't compare a `helmCharts` entry's version with the chart it finds. A registry that doesn't hold it answers `not found`.
- **`kubectl` warns** that the Deployments would violate restricted Pod Security. That's expected: restricted-defaults.yaml gives their pods the settings as Kubernetes creates them.
- **To change a setting later,** edit the blueprint's folder and run its install lines again.

## Point a blueprint at the gateway

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/blueprint-wiring.dark.svg">
  <img alt="In the blueprint's namespace, which l8s connect sets up, the app's pod holds two containers. The app calls http://127.0.0.1:13309 with no key, or a placeholder. The key sidecar, Envoy, is the only container that mounts the l8s-key Secret; it puts bob's key in each request's Authorization header and sends it over HTTPS, checking the gateway's certificate, to the gateway at lemonade.lemonade.svc:13308, which sends it to the engines of the key's tags. NetworkPolicies let the namespace's pods reach only DNS, the gateway, and each other, and let in only its own pods. The sidecar answers /m/&lt;model&gt;/v1/models itself, listing that model alone." src="../../assets/blueprint-wiring.light.svg" width="720">
</picture>

Here's how a blueprint reaches your models without ever holding the key. A blueprint's chart starts its own model server with AMD's `aimchart-llm` chart, under an alias, usually `llm`. Its folder sets, under that alias:

- **`existingService`:** `http://127.0.0.1:13309`, the key sidecar in the app's own pod, in place of a model server.
- **`apiKey`:** a placeholder, `l8s-key-sidecar`. The sidecar replaces whatever key a request carries with bob's.
- **`model`:** a model from the install's `models`. Without it, many blueprints take the first one `/v1/models` lists.

**The key sidecar,** [deploy/blueprints/key-sidecar](../../../deploy/blueprints/key-sidecar), is an Envoy in each pod that calls models, listening only on the pod's `127.0.0.1`. It's the only container that mounts the `l8s-key` Secret. It puts the key in each request's `Authorization`, and sends it to the gateway over TLS, checking the gateway's certificate. So:

- **The app never holds the key,** in its environment, files, or databases, but it can use it, through the sidecar, for anything bob's key allows.
- **Requests sent without a key get one,** such as init containers' waits for `/v1/models`. A wait for `/health` goes to the gateway's `/readyz`.
- **A blueprint that takes the first model `/v1/models` lists** can point at `http://127.0.0.1:13309/m/<model>` instead, where the sidecar lists that model alone.
- **A replaced key needs no restart:** Envoy reads the Secret's file again when Kubernetes updates it. On kind, the sidecar sent the new key 64 seconds after `l8s key rotate`. Until then, requests got 401, since `rotate` closes the old key at once.

## Models, memory, and speed

Blueprints' own defaults, such as Llama 3.3 70B, aren't in the [catalog](../models.md#declare-models), so each playbook names catalog models that suit it.

- **Models that think first,** such as Qwen3.6-35B-A3B, can run out of a blueprint's token or time limits, as in [preventative healthcare](preventative-healthcare.md).
- **Blueprints at one tag share its engines,** with each other and with people's chats and agents. A blueprint adds no GPU memory unless it needs a model or tags no engine serves.
- **Each further engine of Qwen3.6-35B-A3B** takes about 25 to 28 GiB of GPU memory, by its `ctxSize` and slots. [Size engines](../models.md#size-engines) has the rest.
- **An engine runs 4 requests at once,** `engineParallel`, and holds 32 more waiting. A request that waits 300 seconds for a slot, `gateway.slotWaitSeconds`, gets 429 `engine_busy`. A blueprint that sends many at once takes its turn with everyone else at its tags.

## Build a blueprint's image

Some blueprints run an image you build: AMD's, or the Python image its chart names, with what the chart would install at every start installed ahead, pinned by hash, and fixes for the vulnerabilities a scan finds. Lemonnetes doesn't publish them, since they hold Debian's packages, under the GPL among others, whose sources a published image would have to offer. The playbook builds the image from the blueprint's Dockerfile, with each base image named by digest, and checks that it's byte for byte the image the playbook was checked with.

- **You need** Docker with Buildx and its containerd image store, for the build's `type=oci` output. Docker 29.1.3 built the checked images. In PowerShell, `$env:SOURCE_DATE_EPOCH = "0"` comes before the same build line.
- **The build** writes `l8s-bp-<name>.tar` in the clone. Delete it once it's loaded. Docker keeps the base images and its build cache, which `docker builder prune` frees.
- **A digest that differs** means a different Dockerfile, lock, or BuildKit. Don't load it.

Then load the archive into the cluster. The blueprint names its image by tag, with `imagePullPolicy: Never`, so a node without it shows `ErrImageNeverPull`. On kind:

```bash
kind load image-archive l8s-bp-<name>.tar --name <cluster>
```

On K3s, on each host that may run the blueprint's pods. K3s imports it within seconds, and pins it, so the kubelet's image cleanup leaves it:

```bash
sudo install -D -m 600 l8s-bp-<name>.tar /var/lib/rancher/k3s/agent/images/l8s-bp-<name>.tar
```

Loading on Rancher Desktop hasn't been checked.

## Patient data

Lemonnetes is a prototype, not meant for real patient data yet. This maps what it does to HIPAA's technical safeguards, [45 CFR 164.312](https://www.law.cornell.edu/cfr/text/45/164.312), and what you'd add. It claims no compliance: HIPAA also needs administrative and physical safeguards, and business associate agreements, which no software provides.

- **Access control, (a).** Lemonnetes: a key per person, and a label that keeps a tag's data on its own engines; Secrets encrypted in K3s's datastore (`--secrets-encryption`), with the key on the same disk. You add: one install per person, since the blueprints' apps have no sign-in, reached through a port-forward on that person's Kubernetes credentials; LUKS on the disk that holds `/var/lib/rancher/k3s/storage`, since local-path volumes aren't encrypted; and a shorter `JWT_EXPIRES_IN` in Open WebUI than its 4 weeks.
- **Audit controls, (b).** Lemonnetes: a content-free audit line per gateway decision, and the API server's audit log, kept 14 days by default (`l8s install --audit-days` changes it), in files of 100 MB. You add: shipping both off the host, kept as long as your policy says. Treat pod logs as patient data: the clinical orchestrator logs what it finds in each note.
- **Integrity, (c).** Lemonnetes: charts pinned by digest, images pinned by digest or built from the repository and checked by digest, and restricted Pod Security through admission policies. You add: backups off the host. Velero's file-system backup skips `hostPath` volumes, which local-path makes unless its `defaultVolumeType` is `local`.
- **Person or entity authentication, (d).** Lemonnetes: keys stored only as SHA-256 hashes, and issued only by `l8s:operators`. You add: what (a) says, since the apps authenticate no one.
- **Transmission security, (e).** Lemonnetes: TLS to the gateway, from the key sidecar too; WireGuard between hosts; NetworkPolicies that let a blueprint's pods reach only DNS, the gateway, and each other; and no `--internet` once a namespace is set up. You add: TLS in front of an app's page for anyone not on the host.

**Mind the order.** A blueprint that downloads its models as it starts, such as the clinical diagnostic assistant, gets them with `--internet` first, before any patient data enters its namespace. `l8s connect` refuses `--internet` with `--label`, so that step holds only a public key. Then seal the namespace, as the playbook's next step does, and only then bring in patient data, at a tag.

**Telemetry:** Lemonade's pod removes Lemonade's telemetry settings at each start, since its offline mode doesn't stop telemetry export ([issue 9](https://github.com/lemonade-sdk/lemonnetes/issues/9)), and reaches no network. An app's pods reach only DNS, the gateway, and each other, but a browser that loads its page isn't limited, so check each app's own telemetry before patient data reaches it.

## Remove a blueprint

Close its key, and delete the namespace, with everything the install made in it:

```bash
kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
kubectl delete namespace "$ns"
```
