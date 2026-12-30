# Run AMD's solution blueprints

[AMD's solution blueprints](https://github.com/amd-enterprise-ai/solution-blueprints) are ready-made AI apps, from document Q&A to a podcast maker. On Lemonnetes, each one runs in its own namespace and calls your models through the gateway, with one person's key. Pick one below, set up its namespace, and follow its playbook.

The playbooks were checked at AMD's commit `e2126f78c665c4fe9715a153b92ff795023e2c76`, or `bb233d0cc997c3da39fd8f5d1263103f2140c466` where a playbook says so.

## The blueprints

Each uses Qwen3-VL-8B-Instruct unless it says otherwise:

- **[Agentic RAG](agentic-rag.md)** answers questions from your documents, citing the passages it used, with Qwen3-Embedding-0.6B too.
- **[Agentic testing](agentic-testing.md)** tests a website from plain-language scenarios, and writes a pytest module. It needs the internet, and an image you build.
- **[Agentic translation](agentic-translation.md)** translates text with three agents that check each other. It needs an image you build.
- **[AI report generator](ai-report-generator.md)** writes a technical report, with citations.
- **[AutoGen Studio](autogen-studio.md)** builds teams of agents in the browser, and runs them. It needs an image you build.
- **[Chat in the browser](chat.md)** is Open WebUI for one key, or LibreChat for several people, each with their own key, on any of the install's models.
- **[Clinical diagnostic assistant](clinical-diagnostic-assistant.md)** proposes ranked diagnoses from a clinical note, with the evidence for each, on MedGemma 4B on the CPU. Google's terms apply. It needs the internet once, and images you build.
- **[Deskside secure agent gateway](deskside-secure-agent-gateway.md)** runs Claude Code with each command in a sandbox, and audits every call, on Qwen3-Coder-30B-A3B-Instruct. It needs an image you build.
- **[Financial stock intelligence](financial-stock-intelligence.md)** writes a report on a stock from Yahoo Finance, and answers questions about it. It needs the internet, and an image you build.
- **[MRI analysis](mri-analysis.md)** drafts a report on an MRI scan.
- **[PDF to podcast](pdf-to-podcast.md)** turns a PDF into a podcast with two hosts, with kokoro-v1 for speech. It needs the internet once, and an image you build.
- **[Preventative healthcare](preventative-healthcare.md)** drafts emails that invite patients to a screening.

CI runs every playbook's steps as written but PDF to podcast's, on kind on the CPU, in bash and then in PowerShell 7 on Linux ([when](../../../.github/CONTRIBUTING.md#the-install-steps-as-written)). Windows PowerShell 5.1 hasn't run them. AMD's other blueprints have no playbook yet ([#178](https://github.com/lemonade-sdk/lemonnetes/issues/178)): some need routes the gateway doesn't serve, and some run no LLM.

## What Lemonnetes hosts, and what it doesn't

- **The models, not the app:** every model request goes through the gateway, with the key's person and tags. The app's pods, page, and any database run as its chart sets them up, and your data, such as patient records, stays there. Read a blueprint's code before you give it data.
- **One key, mostly no sign-in:** everyone who uses an app, or reaches most apps' ports, acts as its key's person, at its tags. Install one copy per person, or per group that may share a key, each in its own namespace.

## Set up a namespace

Every playbook starts here: you make the blueprint's namespace, give it bob's key, and lock its network down. You need the `l8s` CLI, `kubectl`, Helm 3.17.0 or later, `jq`, and a clone of the repository at the release's tag; run every step from its root. The chart's admission policy, which gives pods the gateway's certificate, needs Kubernetes 1.36 or later. The playbook's first step names the namespace in `ns`, or `$ns` in PowerShell. Then, in the same shell, run these lines, which work in either shell:

```bash
kubectl apply -f deploy/blueprints/restricted-defaults.yaml
l8s connect "$ns" --user bob
kubectl label namespace "$ns" l8s.lemonade-server.ai/blueprint=true
kubectl -n "$ns" apply -f deploy/blueprints/network-policy.yaml
```

- **[restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml)** is a cluster-wide admission policy, so a cluster admin applies it once. In a namespace with the `blueprint=true` label, it fills in what restricted Pod Security requires and a pod leaves unset: no root, user and group 1000, the runtime's default seccomp profile, no privilege escalation, and no capabilities. A pod that asks for root is still refused.
- **`l8s connect`** makes the namespace, with bob's key in the `l8s-key` Secret and a NetworkPolicy that lets its pods reach only cluster DNS, the gateway, and each other ([each part](../connect-apps.md#apps-in-the-cluster)). Add `--label` for tags, or `--internet` for the internet, never both.
- **[network-policy.yaml](../../../deploy/blueprints/network-policy.yaml)** lets only the namespace's own pods reach its pods. A port-forward bypasses it.
- **Volumes** come from the storage class `local-path`, which K3s and Rancher Desktop have. On another distribution, make a class of that name from your default one, as CI does on kind:

  ```bash
  kubectl get storageclass standard -o json | jq '{apiVersion, kind, metadata: {name: "local-path"}, provisioner, reclaimPolicy, volumeBindingMode}' | kubectl apply -f -
  ```

- **amd64 nodes:** AMD's images are built for amd64 alone, so [amd64](../../../deploy/blueprints/amd64/kustomization.yaml) keeps each blueprint's pods there.

The playbook then downloads AMD's chart by its digest, the chart's only pin, and installs it. `kubectl` warns that the Deployments would violate restricted Pod Security: that's expected, since restricted-defaults.yaml fills in their pods' settings. To change a setting later, edit the blueprint's folder and run its install lines again.

## Point a blueprint at the gateway

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/blueprint-wiring.dark.svg">
  <img alt="In the blueprint's namespace, which l8s connect sets up, the app's pod holds two containers. The app calls http://127.0.0.1:13309 with no key, or a placeholder. The key sidecar, Envoy, is the only container that mounts the l8s-key Secret; it puts bob's key in each request's Authorization header and sends it over HTTPS, checking the gateway's certificate, to the gateway at lemonade.lemonade.svc:13308, which sends it to the engines of the key's tags. NetworkPolicies let the namespace's pods reach only DNS, the gateway, and each other, and let in only its own pods. The sidecar answers /m/&lt;model&gt;/v1/models itself, listing that model alone." src="../../assets/blueprint-wiring.light.svg" width="720">
</picture>

A blueprint reaches your models without ever holding the key. Its chart starts its own model server under an alias, usually `llm`. The blueprint's folder points that alias's `existingService` at the key sidecar, `http://127.0.0.1:13309`, sets its `apiKey` to a placeholder, `l8s-key-sidecar`, and names a `model` from the install's `models`, since many blueprints otherwise take the first one `/v1/models` lists.

**The key sidecar,** [deploy/blueprints/key-sidecar](../../../deploy/blueprints/key-sidecar), is an Envoy in each pod that calls models, listening only on `127.0.0.1`. It's the only container that mounts the `l8s-key` Secret, and it sends each request to the gateway over TLS, with bob's key in place of any other. So:

- **The app never holds the key,** but it can use it, through the sidecar, for anything bob's key allows.
- **Requests without a key get one,** such as init containers' waits for `/v1/models`. A wait for `/health` goes to the gateway's `/readyz`.
- **`http://127.0.0.1:13309/m/<model>`** lists that model alone, for a blueprint that takes the first model listed.
- **A replaced key needs no restart:** Envoy reads the Secret again when Kubernetes updates it, 64 seconds after `l8s key rotate` on kind. Until then, requests get 401, since `rotate` closes the old key at once.

## Models, memory, and speed

- **Catalog models:** blueprints' own defaults, such as Llama 3.3 70B, aren't in the [catalog](../models.md#declare-models), so each playbook names catalog models that suit it.
- **Models that think first,** such as Qwen3.6-35B-A3B, can run out of a blueprint's token or time limits.
- **Blueprints at one tag share its engines,** slots, and queue with each other and with people's chats and agents ([bounds](../../design.md#bounds-before-and-after-the-key)). A blueprint adds no GPU memory unless it needs a model or tags no engine serves ([Size engines](../models.md#size-engines)).

## Build a blueprint's image

Some blueprints run an image you build: AMD's, or the Python image its chart names, with what the chart installs at each start installed ahead, pinned by hash, and fixes for the vulnerabilities a scan finds. The playbook builds the image with each base image named by digest, and checks that it's byte for byte the image the playbook was checked with.

- **You need** Docker with Buildx and its containerd image store. In PowerShell, `$env:SOURCE_DATE_EPOCH = "0"` comes before the same build line.
- **The build** writes `l8s-bp-<name>.tar` in the clone. Delete it once it's loaded; `docker builder prune` frees the build cache. A digest that differs means a different Dockerfile, lock, or BuildKit: don't load it.

Then load the archive into the cluster; a node without it shows `ErrImageNeverPull`. Loading on Rancher Desktop hasn't been checked. On kind:

```bash
kind load image-archive l8s-bp-<name>.tar --name <cluster>
```

On K3s, on each host that may run the blueprint's pods. K3s imports and pins it within seconds, so image cleanup leaves it:

```bash
sudo install -D -m 600 l8s-bp-<name>.tar /var/lib/rancher/k3s/agent/images/l8s-bp-<name>.tar
```

## Patient data

Lemonnetes is a prototype, not meant for real patient data yet. This maps what it does to HIPAA's technical safeguards, [45 CFR 164.312](https://www.law.cornell.edu/cfr/text/45/164.312), and what you'd add. It claims no compliance: HIPAA also needs administrative and physical safeguards, and business associate agreements, which no software provides.

- **Access control, (a).** Lemonnetes: a key per person, a label that keeps a tag's data on its own engines, and Secrets encrypted in K3s's datastore, with the key on the same disk. You add: one install per person, reached through a port-forward on that person's Kubernetes credentials, since the apps have no sign-in; LUKS on the disk that holds `/var/lib/rancher/k3s/storage`, since local-path volumes aren't encrypted; and a shorter `JWT_EXPIRES_IN` in Open WebUI than its 4 weeks.
- **Audit controls, (b).** Lemonnetes: a content-free audit line per gateway decision, and the API server's audit log, kept 14 days by default (`l8s install --audit-days`). You add: shipping both off the host, kept as long as your policy says. Treat pod logs as patient data: the clinical orchestrator logs what it finds in each note.
- **Integrity, (c).** Lemonnetes: charts and images pinned or checked by digest, and restricted Pod Security. You add: backups off the host. Velero's file-system backup skips `hostPath` volumes, which local-path makes unless its `defaultVolumeType` is `local`.
- **Person or entity authentication, (d).** Lemonnetes: keys stored only as SHA-256 hashes, and issued only by `l8s:operators`. You add: what (a) says.
- **Transmission security, (e).** Lemonnetes: TLS to the gateway, from the key sidecar too; WireGuard between hosts; and NetworkPolicies that let a blueprint's pods reach only DNS, the gateway, and each other. You add: TLS in front of an app's page for anyone not on the host.

**Mind the order.** A blueprint that downloads models as it starts, such as the clinical diagnostic assistant, gets them with `--internet` first, before any patient data enters its namespace. `l8s connect` refuses `--internet` with `--label`, so that step holds only a public key. Then seal the namespace, as the playbook's next step does, and only then bring in patient data, at a tag.

**Telemetry:** Lemonade's pod removes Lemonade's telemetry settings at each start, since its offline mode doesn't stop telemetry export ([issue 9](https://github.com/lemonade-sdk/lemonnetes/issues/9)), and reaches no network. A browser that loads an app's page isn't limited by NetworkPolicies, so check each app's own telemetry before patient data reaches it.

## Remove a blueprint

Close its key, and delete the namespace, with everything the install made in it:

```bash
kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
kubectl delete namespace "$ns"
```

On K3s, also remove the image archive and the image from each host that loaded them, since K3s pins the image and image cleanup leaves it. The tag is the one the blueprint's build line names:

```bash
sudo rm /var/lib/rancher/k3s/agent/images/l8s-bp-<name>.tar
sudo k3s crictl rmi l8s-bp-<name>:<tag>
```
