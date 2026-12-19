# Contributing to Lemonnetes

Thanks for your interest in Lemonnetes! It's an experimental prototype: its interfaces, structure, and even goals may change. Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes. [GOVERNANCE.md](GOVERNANCE.md) says who maintains Lemonnetes and how decisions are made.

## Issues and pull requests

Ask questions and share ideas in an issue or in the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw). No question is too basic. Small fixes can go straight to a pull request. Anything bigger, such as a new component or dependency, starts with an issue to agree on the approach.

## Labels

Issues are labeled as Lemonade's are.

- **Kind,** set by the issue forms: `bug`, `enhancement`, or `documentation`.
- **Size:** `size::small`, 4 hours or less; `size::medium`, 1 to 2 days; or `size::large`, 2 to 5 days.
- **Area:** pull requests get theirs, and `documentation`, from the files they change.
  - `area::chart`, `area::gateway`, and `area::cli`;
  - `area::control`, with its custom resource definitions and the policy crate;
  - `area::tools`: the code runner, the docs fetcher, and their templates;
  - `area::agents`: deploy/coder and its playbook;
  - `area::ci`: .github and the test tooling.
- **`good first issue`** needs no GPU. Its mentoring note names the files to change, how to check the result, such as the test to run, and the maintainer who answers questions on it.
- **`rfc:open-for-comment`** marks a design in [docs/proposals](../docs/proposals) open for discussion.
- **`help wanted`** asks for outside experience or hardware.
- **`blocked`** waits on upstream.
- **`breaking`,** when an upgrade needs a step, and **`security`** place a pull request in the release notes.

## Your first pull request

Stuck at any step? Ask on the issue, or in the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw).

1. Pick an issue labeled `good first issue`, with a size that fits your time, and say on the issue that you're taking it. Its mentoring note says where to start.
2. Fork the repository on GitHub, clone your fork, and make a branch, such as with `git switch -c fix-install-typo`.
3. Make the change. To try a code change on a cluster, [run it from a clone](#run-it-from-a-clone).
4. Run the checks in [Run the checks yourself](#run-the-checks-yourself) that cover what you changed: spelling, Markdown, and links for a doc, and the commands in Rust's image for a crate.
5. Commit, crediting any AI tool as [AI tools](#ai-tools) says, push the branch to your fork, and open a pull request against `main`. Say what it changes, the issue it closes, such as `Closes #12`, and how you checked it.
6. A maintainer approves the checks before they start, since it's your first, and reviews it. Push fixes to the same branch. Once the [tests](#tests) pass and a maintainer approves, a maintainer merges it.

## How we build Lemonnetes

Lemonnetes follows [Lemonade's philosophy](https://github.com/lemonade-sdk/lemonade/blob/main/docs/dev/philosophy.md). If Kubernetes, K3s, Lemonade, or a maintained upstream tool does the job, we use it. We favor wide compatibility over a strictly optimized configuration. Before review, check your change as reviewers will:

- **Nothing reinvented,** as above.
- **Nothing extra:** can anything be deleted or merged with no loss?
- **Said once:** is this logic, setting, or explanation already somewhere else?
- **Safe by default:** does it widen what anyone can reach, or weaken a default?
- **Tested:** does new behavior come with a test, in the suite that covers it, that fails without the change?
- **Holds up on a shared cluster:** upgrades, restarts, eviction, a full disk.
- **Clear to the person using it:** someone installing for the first time, or connecting an app.

Every error a person can hit says what happened and what to do next, as the CLI's do in [install.rs](../crates/cli/src/install.rs):

```text
l8s: l8s installs K3s on Linux and Rancher Desktop on Windows; here, pass --no-k3s to install on the cluster your kubeconfig reaches
l8s: kernel.yama.ptrace_scope is 0, so an engine could read another engine's memory, and Lemonade's pod won't start: set it to 1 with sudo sysctl kernel.yama.ptrace_scope=1, and in /etc/sysctl.d to keep it
```

## Run it from a clone

The README and the playbooks install the released chart and CLI. To run your changes, build the `l8s` CLI, the gateway's image, and the slim Lemonade image from a clone. Install the clone's chart with them. On Linux, with Docker:

```bash
git clone https://github.com/lemonade-sdk/lemonnetes
cd lemonnetes
docker build --target cli --output . crates
docker build -t l8s-gateway:dev crates
docker build -t l8s-lemonade:dev deploy/lemonade
docker save l8s-gateway:dev l8s-lemonade:dev -o images.tar
export PATH="$PWD:$PATH"
l8s install --chart deploy/chart/lemonnetes --model Qwen3-4B-Instruct-2507-GGUF --gateway-image l8s-gateway:dev --lemonade-image l8s-lemonade:dev --image-archive images.tar
```

On Windows, in PowerShell, `nerdctl` builds the images where Rancher Desktop's Kubernetes finds them:

```powershell
git clone https://github.com/lemonade-sdk/lemonnetes
cd lemonnetes
nerdctl build --target cli-windows --output type=local,dest=. crates
nerdctl --namespace k8s.io build -t l8s-gateway:dev crates
nerdctl --namespace k8s.io build -t l8s-lemonade:dev deploy/lemonade
$env:Path = "$PWD;$env:Path"
l8s install --chart deploy/chart/lemonnetes --model Qwen3-4B-Instruct-2507-GGUF --gateway-image l8s-gateway:dev --lemonade-image l8s-lemonade:dev
```

Build the docs fetcher's image the same way, and name it in `tools.docsFetch.image`:

```bash
docker build -t l8s-docs-fetch:dev deploy/docs-fetch
```

Other distributions load an image you built their own way:

| Distribution | Load an image you built |
| --- | --- |
| K3s | `docker save <image> \| sudo install -D -m 600 /dev/stdin /var/lib/rancher/k3s/agent/images/<name>.tar`. K3s imports it, and its embedded registry shares it with the other hosts |
| RKE2 | `docker save <image> \| sudo /var/lib/rancher/rke2/bin/ctr --address /run/k3s/containerd/containerd.sock -n k8s.io images import -` |
| kubeadm, with containerd | `docker save <image> \| sudo ctr -n k8s.io images import -` |
| k0s | `docker save <image> \| sudo k0s ctr images import -` |
| kind | `kind load docker-image <image>` |
| minikube | `minikube image load <image>` |

A CLI built this way has no release, so `l8s install` needs `--chart`. A release's CLI installs its release's chart by default. To follow a playbook from the clone, use `deploy/chart/lemonnetes` in place of `oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version <version>`.

## Tests

A pull request merges once the **Checks** job passes, which needs the checks in the next three sections. [The release's dry run](#the-releases-dry-run) must pass too, as its **Package the chart, and check the release's files** job shows.

### What every pull request runs

[The checks](workflows/check.yml) run everything in [Run the checks yourself](#run-the-checks-yourself), and:

- Lemonade's [comment check](https://github.com/lemonade-sdk/lemonade/blob/main/tools/check_comment_slop.py) on changed lines;
- the chart's model catalog, which [catalog.py](scripts/catalog.py) must write unchanged from its recorded inputs, offline; nightly, and on a pull request that changes Lemonade's image, the script, or its record, it writes them again from Lemonade and Hugging Face, so upstream changes fail no other pull request;
- promtool tests of the chart's alerts', the dashboard's, and the recording rules' queries;
- a check that the agents workspace's image has CI's Helm, since the chart's unit tests and the spelling check run there;
- Terraform's format and validation of the agents template, and Claude Code's permissions in the workspace image, against Lemonade on the CPU;
- a check that the gateway's Dockerfile builds with the Rust that rust-toolchain.toml pins, as the macOS CLI does;
- the chart's lint and render with the oldest Helm `l8s` takes, `HELM_MINIMUM` in [install.rs](../crates/cli/src/install.rs), too;
- the CLI natively on Windows, on x64 and Arm, and on macOS on Arm, with CI's Helm, and the crates' licenses, advisories, and notices.
- a minute of [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) on each of the gateway's [fuzz targets](../crates/gateway/fuzz/fuzz_targets), its JSON field rules, its multipart forms, its key and body-limit headers, its `/mcp` messages, and the engines' answers and event streams it reads and renames, from seeds its tests gave. Each must keep its invariants, such as a passed body passing again as the engine gets it, or a passed `tools/call` naming the tool control decided when serde_json reads it, as agentgateway does. A failure uploads the input that caused it.
- [cargo-mutants](https://mutants.rs) on the Rust the pull request changes, in four shards, by [mutants.sh](scripts/mutants.sh); nightly, on all of it, in eight. It reports, without failing, each change to the code that no test notices, in the job's summary and as annotations, since some are reachable only from a cluster. [mutants.toml](../crates/.cargo/mutants.toml) leaves out test code and code no output reaches.

A run that fails on its first attempt runs once more on its own, by [retry.yml](workflows/retry.yml): its failed jobs, or the whole run when a job was cancelled or timed out, as a hung checkout is. A job that fails both times has a real failure.

### The end-to-end tests, on the CPU

Jobs run on Linux in K3s, kind, k0s, minikube, RKE2, kubeadm, and k3d across hosts, started by [cluster.sh](scripts/cluster.sh), and on Windows in K3s in a WSL2 distro, started by [start-wsl-k3s.ps1](scripts/start-wsl-k3s.ps1), with Windows' own kubectl, Helm, and `l8s`. Each job:

1. loads the build job's images, with [load-image.sh](scripts/load-image.sh), or `k3s ctr` in the distro on Windows;
2. installs it with the engines in [gateway.yaml](../tests/e2e/gateway.yaml) and [engines.json](../tests/e2e/engines.json);
3. issues keys with `l8s` as a member of `l8s:operators`;
4. reaches the gateway with `l8s env`, and `l8s forward` without a load balancer;
5. checks:
   - the chart's NetworkPolicy, by removing it to show other pods then get through, and restoring it;
   - the [playbook's](../docs/playbooks/lemonade-on-kubernetes.md#collect-its-metrics) metrics NetworkPolicy as written: a pod it admits reads `/metrics`, and another in its namespace stays out;
   - [Lemonade's tests](../tests/e2e/test_lemonade.py) on its pod, [the gateway's tests](../tests/e2e/test_gateway.py), and, with agent-sandbox, [the tools' tests](../tests/e2e/test_tools.py), over TLS;
   - the [agents playbook](../docs/playbooks/agents-with-coder.md)'s [demo.sh](../deploy/coder/demo.sh), with [a small workspace](../tests/e2e/workspace), since CI doesn't build Claude Code's. From the workspace, with a person's key, a streamed Messages request with a tool gets its answer, and the internet and Lemonade's pod stay out of reach.

On each pull request, K3s and Windows run all of it in four jobs each:

- `read`: the suites that leave the install as it is;
- `upgrade`: the NetworkPolicy check and the tests marked `upgrades`;
- `download`: the download Job's tests, and updates under load through the gateway;
- `apps`: the demo, Open WebUI, and the dashboards.

Several hosts run all of their tests in one job, and the demo and the playbook's check of zot in another. Each other cluster runs one `smoke` job: the NetworkPolicy check, the demo, and the tests marked `smoke`, one of each route, tool, and host behavior. Every night, on `main`, [a run](workflows/nightly.yml) runs all of it on every cluster, and fuzzes each target for half an hour. When it fails, it opens an issue labeled `nightly`, or comments on the open one, with each failed job and its annotations. A blueprint playbook's job, which runs its steps as written, runs in this nightly run alone, with `if: inputs.full`, not on pull requests.

| Cluster | The gateway's certificate | Also |
| --- | --- | --- |
| K3s | The chart's own, self-signed | The gateway through K3s's load balancer at the host's address; the tests after an upgrade, as [Run the checks yourself](#run-the-checks-yourself) describes; the tests marked `slow`, which download more than 1 GB, such as image generation's model; Open WebUI and the dashboards, below |
| kind | cert-manager's | — |
| k0s | The chart's own | In the `smoke` job, and nightly in the `read` job, a namespace admin installs the chart after a cluster admin applies its cluster-scoped objects, as [Install as a namespace admin](../docs/playbooks/other-distributions.md#install-as-a-namespace-admin) says. Then again with `--skip-crds` and `gateway.enabled=false` alone |
| minikube, RKE2, and kubeadm | The chart's own | — |
| Several hosts, in k3d | The chart's own | Only the `llamacpp` engines' tests, chat, embeddings, and rerank, where its hosts.yaml places them. The [playbook](../docs/playbooks/several-hosts.md)'s registry certificate and registries.yaml, and its check that zot holds each model's images |
| K3s in WSL2, on Windows | The chart's own | Every engine but Kokoro, the largest, with whisper.cpp transcribing [speech.wav](../tests/e2e/speech.wav) in place of Kokoro's speech; Open WebUI, Claude Code's MCP server, and the dashboards, below |

The other Linux jobs on one host run every engine's tests.

- **Open WebUI, on K3s:** installed as [Connect apps](../docs/playbooks/connect-apps.md#open-webui) says, it streams an answer, its model connections and MCP client trust only the gateway's CA, its pod reaches the gateway but not the internet or Lemonade's pod, and after `l8s key rotate` the gateway refuses the old key. [Apps in the cluster](../docs/playbooks/connect-apps.md#apps-in-the-cluster)'s `l8s connect` then makes a namespace whose finance key the gateway accepts.
- **Open WebUI and Claude Code, on Windows:** Connect apps' steps, in Windows PowerShell, connect a namespace, install Open WebUI, rotate its key, and connect the namespace again. It answers after each, and the gateway refuses the rotated key. Then [Give keys shared tools](../docs/playbooks/shared-tools.md#turn-tools-on)' Windows step adds the tools to Claude Code, and `claude mcp list` shows them connected.
- **The dashboards, on K3s and on Windows:** [dashboards.sh](scripts/dashboards.sh) runs the [dashboards playbook](../docs/playbooks/dashboards.md)'s install as written, its PowerShell block on Windows, and reaches Perses and Prometheus through its port-forwards. Every dashboard query must answer through Perses as its panel needs, and Prometheus must list exactly the alerts the playbook names. Every pod cAdvisor reports must have a scope. No series from the workspaces', sandboxes', or Open WebUI's namespaces may carry a pod, owner, or Job name. On Linux, Remove it then removes the stack, and leaves the Prometheus Operator's CRDs it lists.

### The install steps as written

More jobs run install steps as written, with the pull request's chart, on the CPU, each checking the model's answer:

- the README's [Try it](../README.md#try-it): its Linux steps on K3s, and its Windows steps in PowerShell in Rancher Desktop, with the build job's image and CLI;
- after Try it on K3s, [Lemonade on Kubernetes](../docs/playbooks/lemonade-on-kubernetes.md)'s steps: alice's finance key lists and answers, Issue new keys refuses Lemonade's old `api-key`, and Run it without the gateway lists models, with the models playbook's pin lookup, matching its pin, and the troubleshooting playbook's checks;
- after Try it on Windows, [Give each person a key](../docs/playbooks/lemonade-on-kubernetes.md#give-each-person-a-key)'s check and [Run it without the gateway](../docs/playbooks/lemonade-on-kubernetes.md#run-it-without-the-gateway)'s steps;
- [Run it from a clone](#run-it-from-a-clone)'s Windows steps, in Rancher Desktop, in a clone of the commit, in the nightly run only, since it builds the gateway and the CLI uncached;
- the [demo playbook](../docs/playbooks/run-the-demo.md)'s steps, on kind: Open WebUI's answer, a program the code runner runs through `/mcp` with a person's key, and `demo.sh` reaching the gateway from its workspace. Then the [agents playbook](../docs/playbooks/agents-with-coder.md)'s Give a person an agent, whose key works until it's closed, and Uninstall.
- the [upgrade playbook](../docs/playbooks/upgrade.md#upgrade-in-place)'s in-place steps, in PowerShell in Rancher Desktop, from the latest release's README install, while the playbook upgrades from that release: the answer comes with a key issued before the upgrade.

Lint fails unless a job runs each bash block in the README and `docs/`, and each PowerShell block, extracted with [docs-blocks.py](scripts/docs-blocks.py), or [docs-blocks-exempt.toml](docs-blocks-exempt.toml) gives the reason none does, such as a GPU, a second physical host, or a change to the host. Windows jobs run the PowerShell blocks in Windows PowerShell 5.1, with Windows' own curl, and each fails on a line whose program fails.

Another runs the [several-hosts playbook](../docs/playbooks/several-hosts.md)'s steps 1 to 4 as written, on hosts in containers, one behind ufw, and restarts a host's agent after its join token expires.

The blueprints job runs each [blueprint playbook](../docs/playbooks/blueprints/README.md#the-blueprints)'s steps as written, on kind, one playbook per runner, with a catalog model small enough for the CPU in place of the playbook's, and checks what the blueprint makes through the gateway with bob's key. It runs them in bash, removes the blueprint as the README says, then runs them again in PowerShell 7 on Linux, with the same check: Windows PowerShell 5.1 doesn't run them. [blueprint-blocks.sh](scripts/blueprint-blocks.sh) extracts each playbook's blocks with docs-blocks.py. A pull request runs the legs that took about 10 minutes or less on a runner, MRI analysis, agentic RAG, AutoGen Studio, and chat; the other eight run nightly, each with its time in the job.

A pull request has no release to download, so the README's jobs put its own CLI where the download would leave it. They install its chart in place of the release's, packaged with its gateway's image pinned like the release's. The jobs that run a playbook's commands use its chart and CLI too.

### The build, and its cache

One job builds the images the other jobs load, and the CLI for Linux and Windows. The gateway's [Dockerfile](../crates/Dockerfile) compiles the crates' dependencies in a layer of their own.

- It reads the layers that main's last build saved, so a pull request that changes no dependency compiles only the crates themselves.
- Pull requests only read them, so none can change what another reads.
- A run started by hand on a branch saves layers that only that branch's later runs read.
- The release's builds use no cache.

The jobs that install, but the README's Linux one, start once the build, lint, the chart on Helm 3, and the comment check have passed, so a pull request that fails those starts no cluster.

### The release's dry run

Each pull request also runs the [Release](workflows/release.yml) workflow's dry run, which publishes nothing. It builds these twice, on different runners, and fails unless they match byte for byte:

- the gateway's and the docs fetcher's images, for amd64 and arm64;
- the CLI for Linux, macOS, and Windows, on both;
- the third-party notices.

Then it runs each CLI on its platform.

### Every day, and every week

Daily, and whenever `main`'s values.yaml or the chart's test values change, [a scan](workflows/scan.yml) runs Trivy on every image the chart runs, with every value set and with several hosts, and on the latest release's images. It lists fixable HIGH and CRITICAL vulnerabilities on the **Security** tab. It also keeps one issue, labeled `image-scan`, listing each one in `main`'s images that [trivyignore.yaml](trivyignore.yaml) doesn't. Each is due a week after it's listed: bump its image, or add an entry to trivyignore.yaml with a statement and an `expired_at` about 30 days out. The scan fails once one is overdue, and closes the issue when none is left. Main's pushes and the nightly run fail on any such vulnerability in the images CI builds: the gateway's, the docs fetcher's, and both workspaces'.

A pull request fails only on what it adds. Its Checks build those images and compare each with `main`'s build. The scan compares each image of the chart that the pull request adds or pins anew with `main`'s image of the same repository. A new disclosure in an image the pull request leaves alone doesn't fail it. trivyignore.yaml applies to both sides. A release is held to every finding, with no trivyignore.yaml, at its draft and on the pull request that sets its version.

Weekly and on each push to `main`, [OpenSSF Scorecard](workflows/scorecard.yml) scores the repository's supply-chain practices, lists what it finds on the **Security** tab, and publishes the score to the [Scorecard API](https://scorecard.dev/viewer/?uri=github.com/lemonade-sdk/lemonnetes), which the README's badge shows.

### Run the checks yourself

You need Docker, kubectl, [kind](https://kind.sigs.k8s.io) 0.33.0, [Helm](https://helm.sh/docs/intro/install/) 4.3.3, Python 3.12, `jq`, and `openssl`, and no GPU. Run the commands in one shell, from the repository's root. `pin` prints the image or URL CI uses, from [the pins file](pins/Dockerfile) or the file you name.

Set up, then check spelling, Python, the docs' blocks, Markdown, and links:

```bash
pin() { grep -om1 -- "$1[^ \"']*" "${2:-.github/pins/Dockerfile}"; }
python3 -m venv .venv
.venv/bin/pip install --require-hashes -r tests/requirements.txt
ruff=$(sed -n 's/^  RUFF_VERSION: //p' .github/workflows/check.yml)
typos=$(sed -n 's|.*crate-ci/typos/releases/download/v\([0-9.]*\)/.*|\1|p' deploy/coder/claude-code/Dockerfile)
.venv/bin/pip install "ruff==$ruff" "typos==$typos"
.venv/bin/typos --config .github/typos.toml
.venv/bin/ruff check
.venv/bin/ruff format --check
python3 .github/scripts/docs-blocks.py check
markdownlint=docker.io/davidanson/markdownlint-cli2:v0.24.2
lychee=docker.io/lycheeverse/lychee:0.24.2
docker run --rm -v "$PWD:/workdir:ro" "$markdownlint" --config .github/.markdownlint.yaml "**/*.md" "#.venv" "#.demo" "#.pytest_cache"
docker run --rm -v "$PWD:/input:ro" -w /input "$lychee" --offline --include-fragments --no-progress --hidden .
```

The chart: lint, with every catalog model checked against the schema, two renders that must match, the schema check against Kubernetes 1.36 and 1.37, and the unit tests:

```bash
out=$(mktemp -d)
every=deploy/chart/lemonnetes/tests/all-values.yaml
k3s=$(tr -d '\r\n' < crates/cli/src/install.rs | grep -o 'const K3S_VERSION: &str = "v[^+"]*' | cut -d'"' -f2)
helm lint --strict deploy/chart/lemonnetes --set "deviceGroups={992}" --set gateway.enabled=false --set slimImage=example.com/l8s-lemonade:dev
helm lint --strict deploy/chart/lemonnetes -f "$every"
helm lint --strict deploy/chart/lemonnetes -f deploy/chart/lemonnetes/tests/hosts-values.yaml --set renderWithoutCluster=true --kube-version "$k3s"
catalog=$(docker run --rm -i "$(pin docker.io/mikefarah/yq:)" -o=json -I=0 .models < deploy/chart/lemonnetes/catalog.yaml)
helm lint --strict deploy/chart/lemonnetes --set gateway.enabled=false --set slimImage=example.com/l8s-lemonade:dev --set "deviceGroups={992}" --set "gateway.apiServer.cidrs={192.0.2.1/32}" --set "gateway.apiServer.ports={6443}" --set-json "models=$catalog"
{
  helm template lemonade deploy/chart/lemonnetes --set "deviceGroups={992}" --set gateway.enabled=false --set slimImage=example.com/l8s-lemonade:dev --set metrics.podMonitor.enabled=true
  echo ---
  helm template lemonade deploy/chart/lemonnetes -f "$every" | tee "$out/every.yaml"
  echo ---
  helm template lemonade deploy/chart/lemonnetes -f deploy/chart/lemonnetes/tests/hosts-values.yaml --set renderWithoutCluster=true --kube-version "$k3s"
} > "$out/chart.yaml"
helm template lemonade deploy/chart/lemonnetes -f "$every" | diff "$out/every.yaml" -
crds=$(pin https://raw.githubusercontent.com/datreeio/ .github/workflows/check.yml)
kubeconform=$(pin ghcr.io/yannh/kubeconform:)
skip=Model,ModelDeployment,Tool,SandboxTemplate,SandboxWarmPool
for kubernetes in 1.36.0 "${k3s#v}"; do
  docker run --rm -i "$kubeconform" -strict -summary -kubernetes-version "$kubernetes" -schema-location default -schema-location "$crds" -skip "$skip" - < "$out/chart.yaml"
done
docker build --target tools -t l8s-workspace-tools deploy/coder/claude-code
docker run --rm --network none --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD/deploy/chart:/chart" -w /chart l8s-workspace-tools helm unittest lemonnetes
```

The workflows and scripts:

```bash
actionlint=$(pin docker.io/rhysd/actionlint:)
docker run --rm -v "$PWD:/repo" -w /repo "$actionlint" -color
docker run --rm -v "$PWD:/repo" -w /repo --entrypoint shellcheck "$actionlint" .github/scripts/*.sh deploy/coder/*.sh deploy/coder/claude-code/*.sh tests/e2e/workspace/*.sh
docker run --rm -v "$PWD:/repo:ro" -w /repo "$(pin ghcr.io/zizmorcore/zizmor:)" --offline .
```

In K3s, the end-to-end tests run after an upgrade from the latest release's chart, whose values this chart must still take. Before the first release, the job installs this commit's chart without an upgrade. The upgrade runs with the [playbook's](../docs/playbooks/lemonade-on-kubernetes.md#change-a-setting) CPU command and the [dashboards playbook's](../docs/playbooks/dashboards.md#install-prometheus-and-perses) monitor, alerts, and dashboard. Then the job rolls back, upgrades, uninstalls, and installs again, checking that the model stays on its volume, and the keys stay the same until the uninstall.

To try an upgrade, use a test cluster with a namespace `lemonade` labeled `pod-security.kubernetes.io/enforce=restricted`, and the slim Lemonade image built from deploy/lemonade as `l8s-lemonade:ci` and loaded into it, as below:

```bash
base=$(mktemp -d)
latest=$(git ls-remote --tags --refs origin 'refs/tags/v*' | python3 -I .github/scripts/release-version.py latest)
helm pull oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version "$latest" --untar -d "$base"
helm install lemonade "$base/lemonnetes" --namespace lemonade --set devices=null --set backend=cpu --set settings.ctx_size=8192 --set gateway.enabled=false
kubectl -n lemonade rollout status deploy/lemonade --timeout=15m
kubectl apply --server-side --force-conflicts --field-manager=helm -f deploy/chart/lemonnetes/crds/
helm -n lemonade upgrade lemonade deploy/chart/lemonnetes --reset-then-reuse-values --set "devices.amd\.com/gpu=0" --set backend=cpu --set gateway.enabled=false --set slimImage=l8s-lemonade:ci
```

The end-to-end tests in [`tests/e2e`](../tests/e2e) unload every model, so use a test install. Each test has 10 minutes. Past that, pytest prints every thread's stack and ends the run. In GitHub Actions, the first 10 failures and timeouts, and the command that fails a step of the end-to-end action, also show as errors on the run's page, which anyone can read signed out, with anything like a key redacted.

To test the README's install on a GPU, port-forward to Lemonade's pod as below, and pass the backend and the model:

```bash
.venv/bin/pytest tests --backend vulkan --model Qwen3-4B-Instruct-2507-GGUF
```

With no GPU, run them as the [end-to-end action](actions/e2e-cpu/action.yml) does, in kind on the CPU, without the tools, which need agent-sandbox. [cluster.sh](scripts/cluster.sh) starts kind, k0s, minikube, or k3d as CI does. It refuses K3s, RKE2, and kubeadm, which change the host. kind, minikube, and k3d run on a Docker network in 198.19.128.0/17 that [docker-network.sh](scripts/docker-network.sh) makes ([why](../docs/design.md#distributions-networkpolicy-and-windows)). K3s and k3d take `l8s install`'s flags and files from [crates/cli/src/k3s](../crates/cli/src/k3s), so they enforce its [hardening](../docs/security.md#the-clusters-own-hardening), and k3d's kubelets need the host's kernel settings in its `90-kubelet.conf`, as `sudo sysctl -p` sets them. Outside CI, it keeps its files in a new temporary directory, and prints the `KUBECONFIG` and `PATH` to use last:

```bash
eval "$(bash .github/scripts/cluster.sh kind | tail -n 2)"
docker build -t l8s-gateway:ci crates
docker build -t l8s-lemonade:ci deploy/lemonade
docker build --target cli --output type=local,dest=/tmp/l8s-bin crates
kind load docker-image l8s-gateway:ci l8s-lemonade:ci --name l8s
mkdir -p /tmp/l8s-e2e
node=$(kubectl get nodes -o jsonpath='{.items[0].metadata.name}')
cat > /tmp/l8s-e2e/gateway.yaml <<EOF
gateway: {enabled: true, image: l8s-gateway:ci}
slimImage: l8s-lemonade:ci
node: $node
service: {type: ClusterIP}
tools: {enabled: false}
EOF
kubectl create namespace lemonade
kubectl label namespace lemonade pod-security.kubernetes.io/enforce=restricted
helm install lemonade deploy/chart/lemonnetes --namespace lemonade --set devices=null --set backend=cpu --set settings.ctx_size=8192 -f tests/e2e/models.yaml -f tests/e2e/gateway.yaml -f tests/e2e/engines.json -f /tmp/l8s-e2e/gateway.yaml
kubectl -n lemonade rollout status deploy/lemonade --timeout=15m
kubectl -n lemonade rollout status deploy/lemonade-gateway --timeout=5m
```

The Service is the gateway's, so test Lemonade itself on its pod, with its own key:

```bash
kubectl -n lemonade port-forward deploy/lemonade 13308:13305 >/tmp/l8s-e2e/port-forward.log 2>&1 &
forward=$!
curl -sf --retry 60 --retry-delay 1 --retry-all-errors -o /dev/null http://localhost:13308/live
export OPENAI_BASE_URL=http://localhost:13308/v1
OPENAI_API_KEY=$(kubectl -n lemonade get secret lemonade-api-key -o jsonpath='{.data.api-key}' | base64 -d)
export OPENAI_API_KEY
.venv/bin/pytest tests --backend cpu --model Qwen3-0.6B
kill "$forward"
```

Then issue the tests' keys as a member of `l8s:operators`. The gateway's and the download Job's tests upgrade the install, so they need `--upgrades`. `-m "not slow"` skips tests that download more than 1 GB. Once control deletes the expired Session, after every Session made before it, the gateway knows every key:

```bash
export PATH=/tmp/l8s-bin:$PATH
l8s user add alice --clearance finance,legal
l8s user add bob --clearance legal
for n in $(seq 4); do l8s user add "person-$n" --clearance finance; done
export L8S_AS=ci-operator L8S_AS_GROUPS=l8s:operators
KEY_PUBLIC=$(l8s key create --user alice --expires 1h)
KEY_FINANCE=$(l8s key create --user alice --label finance --expires 1h)
KEY_FINANCE_LEGAL=$(l8s key create --user alice --label finance,legal --expires 1h)
KEY_LEGAL=$(l8s key create --user bob --label legal --expires 1h)
KEY_CLOSED=$(l8s key create --user bob --label legal --expires 1h)
printf '%s' "$KEY_CLOSED" | l8s key close
KEYS_PEOPLE=$(for n in $(seq 4); do l8s key create --user "person-$n" --label finance --expires 1h; done)
KEY_EXPIRED=l8s-$(openssl rand -hex 32)
expired=$(printf '%s' "$KEY_EXPIRED" | sha256sum | cut -d' ' -f1)
uid=$(kubectl -n lemonade get user bob -o jsonpath='{.metadata.uid}')
kubectl -n lemonade create --as ci-operator --as-group l8s:operators -f - <<EOF
{apiVersion: l8s.lemonade-server.ai/v1alpha1, kind: Session, spec: {label: [legal], expiresAt: "2026-01-01T00:00:00Z"},
 metadata: {name: $expired, ownerReferences: [{apiVersion: l8s.lemonade-server.ai/v1alpha1, kind: User, name: bob, uid: $uid}]}}
EOF
export KEY_PUBLIC KEY_FINANCE KEY_FINANCE_LEGAL KEY_LEGAL KEY_CLOSED KEY_EXPIRED KEYS_PEOPLE
l8s forward >/tmp/l8s-e2e/port-forward-gateway.log 2>&1 &
eval "$(l8s env --shell sh --gateway-url https://localhost:13308/v1)"
export GATEWAY_CA=$L8S_CA
curl -sf --cacert "$GATEWAY_CA" --retry 60 --retry-delay 1 --retry-all-errors -o /dev/null https://localhost:13308/readyz
kubectl -n lemonade wait --for=delete "session/$expired" --timeout=2m
.venv/bin/pytest tests/e2e/test_gateway.py --backend cpu --model Qwen3-0.6B --gateway https://localhost:13308 --upgrades -m "not slow"
.venv/bin/pytest tests/e2e/test_download.py --upgrades --gateway https://localhost:13308
```

End the port-forward and delete the cluster with `kind delete cluster --name l8s`, and its network with `docker network rm l8s-kind`, when you're done.

The Rust crates in [`crates`](../crates) build with the toolchain [rust-toolchain.toml](../crates/rust-toolchain.toml) pins. Their `shuttle` feature runs control's requests and the gateway's admission to engines under thousands of [shuttle](https://github.com/awslabs/shuttle) thread schedules. It prints a failing one for `shuttle::replay`.

These commands run in Rust's image, with iproute2 added for `l8s join`'s tests, with caches in `/tmp/l8s-cargo`, and write nothing to your home directory. The CLI's tests run your Helm. The API-server tests apply the custom resource definitions, and the chart's roles and admission policies as your Helm renders them, against a throwaway [kind](https://kind.sigs.k8s.io) cluster:

```bash
mkdir -p /tmp/l8s-cargo
docker build --target test -t l8s-crates-test crates
image=l8s-crates-test
rust() {
  docker run --rm --network host --user "$(id -u):$(id -g)" -v /tmp/l8s-cargo:/cache -v "$PWD:/repo" -v "$(command -v helm):/usr/local/bin/helm:ro" -w /repo/crates -e CARGO_HOME=/cache/cargo -e RUSTUP_HOME=/cache/rustup -e CARGO_TARGET_DIR=/cache/target -e L8S_KUBECONFIG=/cache/kubeconfig "$image" "$@"
}
rust cargo fmt --all --check
rust cargo clippy --workspace --all-targets --locked -- -D warnings
rust cargo clippy -p control -p gateway --all-targets --features shuttle --locked -- -D warnings
rust cargo test --workspace --locked
rust cargo test -p control --features shuttle --lib --locked
rust cargo test -p gateway --features shuttle --lib --locked
bash .github/scripts/docker-network.sh l8s-kind
KIND_EXPERIMENTAL_DOCKER_NETWORK=l8s-kind kind create cluster --name l8s-test --wait 5m --kubeconfig /tmp/l8s-cargo/kubeconfig --image "$(pin kindest/node:)"
rust cargo test --workspace --locked --test kube -- --ignored
rust cargo test -p cli --bins --locked -- --ignored
kind delete cluster --name l8s-test --kubeconfig /tmp/l8s-cargo/kubeconfig
docker network rm l8s-kind
```

Fuzzing builds libFuzzer, which needs a C++ compiler that Rust's slim image lacks, so it runs on your host, with [rustup](https://rustup.rs) and a C++ compiler there. To fuzz one of the gateway's targets, such as `fields`, for a minute, with the nightly Rust and cargo-fuzz the fuzz job pins:

```bash
nightly=$(sed -n 's/^      FUZZ_TOOLCHAIN: //p' .github/workflows/check.yml)
fuzz=$(sed -n 's|.*cargo-fuzz/releases/download/\([0-9.]*\)/.*|\1|p' .github/workflows/check.yml)
rustup toolchain install "$nightly" --profile minimal
cargo install --locked "cargo-fuzz@$fuzz"
(cd crates/gateway && mkdir -p fuzz/corpus/fields && cargo "+$nightly" fuzz run fields fuzz/corpus/fields fuzz/seeds/fields -- -max_total_time=60)
```

A failing input lands in `crates/gateway/fuzz/artifacts/fields`. To run one again, such as the one a failed job uploads, give its path in place of the two folders.

The tests fail if the chart's [custom resource definitions](../deploy/chart/lemonnetes/crds) differ from control's. After changing control's types, write them:

```bash
rust env L8S_BLESS=1 cargo test -p control --locked --test crds
```

CI runs the end-to-end tests only on the CPU. When you change the chart, state the GPU backends and hardware the tests passed on. Install with `--set backend=<name>`, and run with `--backend <name>`. Without a GPU, say so, and a maintainer will run them.

### Rules for chart changes

- **Never need `null` to turn a value off.** An upgrade with `--reset-then-reuse-values` drops a `null` that overrides a stored value, and the default comes back. Use 0, `false`, or an empty string.
- **Keep what an install of `main`'s chart relies on:** the values `main` accepts, the selector labels, the PersistentVolumeClaim's name, and the Secret's name and keys. The upgrade test on K3s checks them. A change that must break one starts with an issue.
- **Use only APIs that Kubernetes 1.36 serves.** Lemonnetes supports Kubernetes 1.36 to 1.37. CI runs 1.36 on kind and 1.37 elsewhere, and checks the chart against 1.36 and 1.37. The chart's `kubeVersion` refuses older clusters.

### Pinned versions

| Updated by | Pins |
| --- | --- |
| Dependabot | The actions; the test requirements and the docs fetcher's; the Rust crates and the toolchain in rust-toolchain.toml; the base images of the Dockerfiles in crates, deploy/coder/claude-code, deploy/docs-fetch, and tests/e2e/workspace; Open WebUI's image in [its values](../deploy/open-webui/values.yaml); Lemonade's image in [values.yaml](../deploy/chart/lemonnetes/values.yaml), its tag and digest together, with the catalog, which the [Catalog](workflows/catalog.yml) workflow writes again on Dependabot's pull request, as [the catalog's push](#the-catalogs-push) says; the images CI, the release, and the scan run, in [the pins file](pins/Dockerfile), with kind's, K3s's, and k0s's held to patch releases; and the agents template's Terraform providers |
| Hand, in [check.yml](workflows/check.yml) and [scan.yml](workflows/scan.yml) | Every version and commit but the actions', such as Helm, ruff, cargo-deny, and the schema catalog's |
| Hand, in [release.yml](workflows/release.yml) | Helm, Xcode, cargo-deny, as check.yml pins it, nfpm, the cosign that cosign-installer installs, Artifact Hub's ah, and krew and Scoop's installer, which the package-managers job installs |
| Hand, in [install.rs](../crates/cli/src/install.rs) | `HELM_MINIMUM`, the oldest Helm `l8s` takes and the chart's Helm 3 job runs: raise it, and the requirements in the README and [the playbook](../docs/playbooks/lemonade-on-kubernetes.md#requirements), when `l8s` or the chart needs a newer Helm |
| Hand, in the gateway's [Dockerfile](../crates/Dockerfile) | Rust's version, in the base image and `RUSTUP_TOOLCHAIN`, with each Dependabot bump of rust-toolchain.toml, which Checks holds them to; zig, cargo-zigbuild, cargo-auditable, which the macOS build also installs, and cargo-about |
| Hand, in the agents workspace's [Dockerfile](../deploy/coder/claude-code/Dockerfile) | Helm, typos, Claude Code, and the Debian snapshot, which the [test workspace's](../tests/e2e/workspace/Dockerfile) matches: a later date brings Debian's security updates |
| Dependabot, then hand | zot's chart: Dependabot bumps [Chart.yaml](../deploy/chart/lemonnetes/Chart.yaml) and Chart.lock, then `helm dependency update deploy/chart/lemonnetes` on its branch writes the archive in `charts/`, which the lint job checks, and its version goes in [about.hbs](../crates/about.hbs). Coder's image: Dependabot bumps it in [the pins file](pins/Dockerfile), then a person sets its tag and digest in [deploy/coder/values.yaml](../deploy/coder/values.yaml), which the lint job holds to the pin, and the Coder chart of the same version in [demo.sh](../deploy/coder/demo.sh), on its branch |
| Hand, in the slim Lemonade image's [Dockerfile](../deploy/lemonade/Dockerfile) | `SNAPSHOT`, the moment of Debian's archive it installs from, once Debian fixes a HIGH or CRITICAL vulnerability in it, since the Release workflow's Trivy check fails every pull request until then; the Mesa source RADV is built from, with each Mesa a new snapshot brings, which the build checks; and [its sources.txt](../deploy/lemonade/sources.txt) with either, which the Release workflow checks too. Dependabot moves its `FROM` images, with Lemonade's in values.yaml |
| Hand, in [sources.txt](../deploy/docs-fetch/sources.txt) | The sources of the docs fetcher's copyleft code, with each change of its lxml or base image; the Release workflow fails until they match |
| Hand, elsewhere | The versions in [cluster.sh](scripts/cluster.sh), the [end-to-end action](actions/e2e-cpu/action.yml), the CLI's [install.rs](../crates/cli/src/install.rs), the README, and the playbooks, with the images in [deploy/monitoring](../deploy/monitoring) and [deploy/blueprints](../deploy/blueprints) |

A pin by hand changes with its checksum or digest. A new Rust or zig, or a new MinGW-w64 or GCC in the Dockerfile's Debian, also updates [about.hbs](../crates/about.hbs)'s versions and license texts. Keep kind, the schema check, and the chart's `kubeVersion` on the oldest supported Kubernetes.

Admins release from the browser, as [RELEASING.md](RELEASING.md) describes. Every pull request checks that the chart's version is a release's, `0.MINOR.PATCH-alpha.N` with N rising from 1, or `0.MINOR.PATCH` after the alphas, no earlier than the latest release, and that the README and the playbooks use it everywhere, such as in the chart's `--version`, the CLI's downloads, and the tag the agents demo clones.

#### The catalog's push

The Catalog workflow pushes a Lemonade bump's catalog and record to Dependabot's pull request with `GITHUB_TOKEN`, raised to write contents for that one job, which refuses any branch outside `dependabot/`. A separate job without write access runs `catalog.py`. GitHub holds the checks of a `GITHUB_TOKEN` push: someone with write access starts them with **Approve workflows to run** in the merge box. Once the workflow pushes, Dependabot stops rebasing that pull request; comment `@dependabot recreate` to start it over. To write the catalog yourself, run `python3 .github/scripts/catalog.py`, and commit catalog.yaml and catalog-inputs.json.

On every pull request, [catalog-pins.py](scripts/catalog-pins.py) checks each pin it adds or changes against Hugging Face's download URL at the commit the record names, and lists each one's commit, with its author and date, on the run's page for the review. Nightly and on `main`, it checks every pin. A new SHA-256 for a file the catalog already pins, a file swapped under its old name, fails unless [catalog-reuploads.txt](catalog-reuploads.txt) allows it with a line of the repository and path, the new SHA-256, and why. Only a maintainer adds that line, after checking the uploader's note on the change.

## AI tools

Much of Lemonnetes's code is written with AI coding agents. A maintainer reviews and merges every change, and every change passes the [tests](#tests): unit tests, Shuttle's concurrency tests, and end-to-end tests on K3s, other Kubernetes distributions, and Windows.

You may use AI tools under the same rules, and under [Lemonade's AI content policy](https://github.com/lemonade-sdk/lemonade/blob/main/docs/dev/ai-content-policy.md), which Lemonnetes follows. Write your issues, discussions, pull request descriptions, comments, and Discord messages yourself. You're responsible for the code you submit: understand it, review the full diff yourself, remove unrelated or unnecessary changes, and test it locally where you can. Credit the tool with a `Co-Authored-By:` trailer.

## License

What you contribute is licensed under [Apache-2.0](../LICENSE), as section 5 of the license sets out. There's no sign-off or contributor agreement, and new files need no license header.
