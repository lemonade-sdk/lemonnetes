# Contributing to Lemonnetes

Welcome, and thanks for your interest! This page takes you from a fresh clone to your first merged pull request, then serves as the reference for CI and the repository's rules. You need no GPU, and the end-to-end tests are pytest.

Lemonnetes is an experimental prototype: its interfaces, structure, and even goals may change. Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes. [GOVERNANCE.md](GOVERNANCE.md) says who maintains Lemonnetes and how decisions are made.

## Issues and pull requests

Ask questions and share ideas in an issue or in the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw). No question is too basic. Small fixes can go straight to a pull request. Anything bigger, such as a new component or dependency, starts with an issue.

## Your first pull request

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../docs/assets/first-pr.dark.svg">
  <img alt="1: pick an issue labeled good first issue. 2: fork the repository and make a branch. 3: make the change, and run it from a clone to try it on a cluster. 4: run the checks that cover what you changed. 5: open the pull request against main. 6: a maintainer approves the checks before they start, reviews, and merges it once the tests pass." src="../docs/assets/first-pr.light.svg" width="720">
</picture>

Stuck? Ask on the issue, or on Discord.

1. **Pick an issue** labeled `good first issue`, with a [size](#labels) that fits your time, and say on it that you're taking it. Its mentoring note says where to start.
2. **Fork and branch.** Fork the repository on GitHub, clone your fork, and make a branch, such as with `git switch -c fix-install-typo`.
3. **Make the change.** To try a code change on a cluster, [run it from a clone](#run-it-from-a-clone). [How we build Lemonnetes](#how-we-build-lemonnetes) says what reviewers look for.
4. **Run the checks** that cover what you changed, from [Run the checks yourself](#run-the-checks-yourself): spelling, Markdown, and links for a doc; the Rust commands for a crate.
5. **Open the pull request** against `main`, crediting any AI tool as [AI tools](#ai-tools) says. Say what it changes, the issue it closes, such as `Closes #12`, and how you checked it.
6. **Get it reviewed.** Since it's your first, a maintainer approves the checks before they start. Push fixes to the same branch. Once the [tests](#tests) pass and a maintainer approves, it's merged.

## Run it from a clone

To run your changes, build the `l8s` CLI, the gateway's image, and the slim Lemonade image from a clone, and install the clone's chart with them. On Linux, with Docker:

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

Other distributions load images their own way:

- **K3s:** `docker save <image> | sudo install -D -m 600 /dev/stdin /var/lib/rancher/k3s/agent/images/<name>.tar`. K3s imports it, and its embedded registry shares it with the other hosts.
- **RKE2:** `docker save <image> | sudo /var/lib/rancher/rke2/bin/ctr --address /run/k3s/containerd/containerd.sock -n k8s.io images import -`
- **kubeadm, with containerd:** `docker save <image> | sudo ctr -n k8s.io images import -`
- **k0s:** `docker save <image> | sudo k0s ctr images import -`
- **kind:** `kind load docker-image <image>`
- **minikube:** `minikube image load <image>`

A CLI built this way has no release, so `l8s install` needs `--chart`. To follow a playbook from the clone, use `deploy/chart/lemonnetes` in place of `oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version <version>`.

## Run the checks yourself

CI runs every check, but run the ones that cover your change first. You need Docker, kubectl, [kind](https://kind.sigs.k8s.io) 0.33.0, [Helm](https://helm.sh/docs/intro/install/) 4.3.3, Python 3.12, `jq`, and `openssl`. Run the commands in one shell, from the repository's root. `pin` prints the image or URL CI uses, from [the pins file](pins/Dockerfile) or the file you name.

### Spelling, Python, the docs' blocks, Markdown, and links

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

### The chart

Lint, with every catalog model checked against the schema, two renders that must match, the schema check against Kubernetes 1.36 and 1.37 and Lemonnetes's own CRDs, and the unit tests and refusals:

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
mkdir "$out/schemas"
docker run --rm -i "$(pin docker.io/mikefarah/yq:)" -N '.spec.versions[] as $v | (.spec.names.kind | downcase) + "_" + $v.name + " " + ($v.schema.openAPIV3Schema | @json)' < deploy/chart/lemonnetes/crds/l8s.yaml |
  while read -r name schema; do echo "$schema" > "$out/schemas/$name.json"; done
for kubernetes in 1.36.0 "${k3s#v}"; do
  docker run --rm -i -v "$out/schemas:/schemas:ro" "$kubeconform" -strict -summary -kubernetes-version "$kubernetes" -schema-location default -schema-location "$crds" -schema-location '/schemas/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json' -skip SandboxTemplate,SandboxWarmPool - < "$out/chart.yaml"
done
yq=$(pin docker.io/mikefarah/yq:)
comm -13 <(docker run --rm -i "$yq" -N 'select(.metadata.labels["rbac.authorization.k8s.io/aggregate-to-admin"] == "true") | .rules[].resources[]' < "$out/chart.yaml" | sort -u) \
  <(docker run --rm -i "$yq" -N 'select(.kind == "Role") | .rules[] | select(.apiGroups[] == "l8s.lemonade-server.ai") | .resources[]' < "$out/chart.yaml" | sort -u) | grep . && exit 1
docker build --target tools -t l8s-workspace-tools deploy/coder/claude-code
docker run --rm --network none --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD/deploy/chart:/chart" -w /chart l8s-workspace-tools sh -c 'helm unittest lemonnetes && sh lemonnetes/tests/refusals.sh lemonnetes'
```

### The workflows and scripts

```bash
actionlint=$(pin docker.io/rhysd/actionlint:)
docker run --rm -v "$PWD:/repo" -w /repo "$actionlint" -color
docker run --rm -v "$PWD:/repo" -w /repo --entrypoint shellcheck "$actionlint" .github/scripts/*.sh deploy/coder/*.sh deploy/coder/claude-code/*.sh tests/e2e/workspace/*.sh deploy/chart/lemonnetes/files/*.sh deploy/chart/lemonnetes/tests/*.sh
docker run --rm -v "$PWD:/repo:ro" -w /repo "$(pin ghcr.io/zizmorcore/zizmor:)" --offline .
```

### The Rust crates

These commands run in Rust's image, with caches in `/tmp/l8s-cargo`, and write nothing to your home directory. The `shuttle` feature runs control's requests and the gateway's admission under thousands of [shuttle](https://github.com/awslabs/shuttle) thread schedules, and prints a failing one for `shuttle::replay`. The API-server tests use a throwaway kind cluster:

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

After changing control's types, regenerate the chart's [custom resource definitions](../deploy/chart/lemonnetes/crds), or the tests fail:

```bash
rust env L8S_BLESS=1 cargo test -p control --locked --test crds
```

### Fuzzing

Fuzzing needs a C++ compiler that Rust's slim image lacks, so it runs on your host, with [rustup](https://rustup.rs). To fuzz the gateway's `fields` target for a minute, with the nightly Rust and cargo-fuzz CI pins:

```bash
nightly=$(sed -n 's/^      FUZZ_TOOLCHAIN: //p' .github/workflows/check.yml)
fuzz=$(sed -n 's|.*cargo-fuzz/releases/download/\([0-9.]*\)/.*|\1|p' .github/workflows/check.yml)
rustup toolchain install "$nightly" --profile minimal
cargo install --locked "cargo-fuzz@$fuzz"
(cd crates/gateway && mkdir -p fuzz/corpus/fields && cargo "+$nightly" fuzz run fields fuzz/corpus/fields fuzz/seeds/fields -- -max_total_time=60)
```

A failing input lands in `crates/gateway/fuzz/artifacts/fields`. To replay one, give its path in place of the two folders.

### The end-to-end tests

The end-to-end tests in [`tests/e2e`](../tests/e2e) unload every model, so use a test install. A test that runs past 10 minutes prints every thread's stack and ends the run.

With no GPU, run them as the [end-to-end action](actions/e2e-cpu/action.yml) does: in kind, on the CPU, without the tools, which need agent-sandbox. [cluster.sh](scripts/cluster.sh) starts kind, k0s, minikube, or k3d as CI does. Start kind, then build, load, and install:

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

Then issue the tests' keys as a member of `l8s:operators`, and run the gateway's and the download Job's tests. They upgrade the install, so they need `--upgrades`. `-m "not slow"` skips tests that download more than 1 GB:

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

When you're done, end the port-forward, then run `kind delete cluster --name l8s` and `docker network rm l8s-kind`.

To test the Quickstart's install on a GPU, port-forward to Lemonade's pod as above, passing the backend and model:

```bash
.venv/bin/pytest tests --backend vulkan --model Qwen3-4B-Instruct-2507-GGUF
```

CI runs the end-to-end tests only on the CPU. When you change the chart, state the GPU backends and hardware the tests passed on, installed with `--set backend=<name>` and run with `--backend <name>`. Without a GPU, say so, and a maintainer will run them.

To try an upgrade, use a test cluster with a namespace `lemonade` labeled `pod-security.kubernetes.io/enforce=restricted`, and `l8s-lemonade:ci` built and loaded as above:

```bash
base=$(mktemp -d)
latest=$(git ls-remote --tags --refs origin 'refs/tags/v*' | python3 -I .github/scripts/release-version.py latest)
helm pull oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version "$latest" --untar -d "$base"
helm install lemonade "$base/lemonnetes" --namespace lemonade --set devices=null --set backend=cpu --set settings.ctx_size=8192 --set gateway.enabled=false
kubectl -n lemonade rollout status deploy/lemonade --timeout=15m
kubectl apply --server-side --force-conflicts --field-manager=helm -f deploy/chart/lemonnetes/crds/
helm -n lemonade upgrade lemonade deploy/chart/lemonnetes --reset-then-reuse-values --set "devices.amd\.com/gpu=0" --set backend=cpu --set gateway.enabled=false --set slimImage=l8s-lemonade:ci
```

Good to know:

- **cluster.sh refuses K3s, RKE2, and kubeadm,** which change the host.
- **kind, minikube, and k3d** run on a Docker network in 198.19.128.0/17 that [docker-network.sh](scripts/docker-network.sh) makes ([why](../docs/design.md#distributions-networkpolicy-and-windows)).
- **K3s and k3d enforce `l8s install`'s [hardening](../docs/security.md#the-clusters-own-hardening).** k3d's kubelets need the host's kernel settings, as `sudo sysctl -p` sets them.

## How we build Lemonnetes

Lemonnetes follows [Lemonade's philosophy](https://github.com/lemonade-sdk/lemonade/blob/main/docs/dev/philosophy.md). If Kubernetes, K3s, Lemonade, or a maintained upstream tool does the job, we use it, and we favor wide compatibility over a strictly optimized configuration. Check your change as reviewers will:

- **Nothing reinvented,** as above.
- **Nothing extra:** can anything be deleted or merged with no loss?
- **Said once:** is this logic, setting, or explanation already somewhere else?
- **Safe by default:** does it widen what anyone can reach, or weaken a default?
- **Tested:** does new behavior come with a test, in the suite that covers it, that fails without the change?
- **Holds up on a shared cluster:** upgrades, restarts, eviction, a full disk.
- **Clear to the person using it:** someone installing for the first time, or connecting an app.

Every error says what happened and what to do next, as the CLI's do in [install.rs](../crates/cli/src/install.rs):

```text
l8s: l8s installs K3s on Linux and Rancher Desktop on Windows; here, pass --no-k3s to install on the cluster your kubeconfig reaches
l8s: kernel.yama.ptrace_scope is 0, so an engine could read another engine's memory, and Lemonade's pod won't start: set it to 1 with sudo sysctl kernel.yama.ptrace_scope=1, and in /etc/sysctl.d to keep it
```

### Rules for chart changes

- **Never need `null` to turn a value off.** An upgrade with `--reset-then-reuse-values` drops it, and the default comes back. Use 0, `false`, or an empty string.
- **Keep what an install of `main`'s chart relies on:** the values `main` accepts, the selector labels, the PersistentVolumeClaim's name, and the Secret's name and keys. The upgrade test checks them. Breaking one starts with an issue.
- **Use only APIs that Kubernetes 1.36 serves.** Lemonnetes supports Kubernetes 1.36 to 1.37, and the chart's `kubeVersion` refuses older clusters.

## AI tools

Much of Lemonnetes's code is written with AI coding agents. A maintainer reviews and merges every change, and every change passes the [tests](#tests).

You may use AI tools under the same rules, and under [Lemonade's AI content policy](https://github.com/lemonade-sdk/lemonade/blob/main/docs/dev/ai-content-policy.md), which Lemonnetes follows. Write your issues, discussions, pull request descriptions, comments, and Discord messages yourself. You're responsible for the code you submit: understand it, review the full diff yourself, remove unrelated or unnecessary changes, and test it locally where you can. Credit the tool with a `Co-Authored-By:` trailer.

## Tests

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../docs/assets/ci-map.dark.svg">
  <img alt="A pull request runs lint, the build, Helm 3's chart check, and the comment check; the install jobs wait for them. On the CPU: 8 jobs on K3s (read, upgrade, five download jobs, and apps); 10 on Windows, in K3s in WSL2, the same with apps split in three; 3 on several hosts in k3d (tests, upgrade, and apps); and 1 smoke job each on kind, k0s, minikube, RKE2, and kubeadm. Beside them: the release's dry run, and more checks, such as cargo-mutants in 8 shards, a minute of fuzzing per target, arm64, and the playbooks as written. A pull request merges once Checks and the dry run pass. Nightly, on main: every job on every cluster, the full 8 each, cargo-mutants in 8 shards, half an hour of fuzzing per target, and the other blueprints; a failure opens an issue labeled nightly, or comments on the open one." src="../docs/assets/ci-map.light.svg" width="720">
</picture>

A pull request merges once **Checks** and [the release's dry run](#the-releases-dry-run), **Package the chart, and check the release's files**, pass.

A run that fails on its first attempt runs once more on its own, by [retry.yml](workflows/retry.yml): its failed jobs, or the whole run when a job was cancelled or timed out, as a hung checkout is. A job that fails both times has a real failure.

### What every pull request runs

[The checks](workflows/check.yml) run everything in [Run the checks yourself](#run-the-checks-yourself), and:

- **Comments:** Lemonade's [comment check](https://github.com/lemonade-sdk/lemonade/blob/main/tools/check_comment_slop.py) on changed lines.
- **The model catalog:** [catalog.py](scripts/catalog.py) writes it unchanged from its recorded inputs, offline.
- **Monitoring and agents:** promtool tests of the alerts', dashboard's, and recording rules' queries; Terraform's checks of the agents template; and Claude Code's permissions in the workspace image.
- **Versions and platforms:** the Rust that rust-toolchain.toml pins, the oldest Helm `l8s` takes, and the CLI natively on Windows, on x64 and Arm, and on macOS on Arm. Also the crates' licenses, advisories, and notices.
- **Fuzzing:** a minute of [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) on each of the gateway's [fuzz targets](../crates/gateway/fuzz/fuzz_targets), from the seeds its tests gave, uploading any input that fails.
- **Mutants:** [cargo-mutants](https://mutants.rs) on the Rust the pull request changes, in eight shards, by [mutants.sh](scripts/mutants.sh); nightly, on a sixth of all of it in turn, also in eight, so on all of it every six nights. It reports, without failing, each change to the code that no test notices, in the job's summary and as annotations, since some are reachable only from a cluster. [mutants.toml](../crates/.cargo/mutants.toml) leaves out test code and code no output reaches.

### The end-to-end tests, on the CPU

Jobs run on Linux in K3s, kind, k0s, minikube, RKE2, kubeadm, and k3d across hosts, started by [cluster.sh](scripts/cluster.sh). On Windows, they run in K3s in WSL2, with Windows' own kubectl, Helm, and `l8s`. Each job installs the build job's images with the engines in [engines.json](../tests/e2e/engines.json), and checks:

- **NetworkPolicy:** the chart's, by removing it to show other pods then get through; and the [metrics playbook's](../docs/playbooks/lemonade-on-kubernetes.md#collect-its-metrics), as written.
- **The suites:** [Lemonade's tests](../tests/e2e/test_lemonade.py) on its pod, [the gateway's](../tests/e2e/test_gateway.py), and, with agent-sandbox, [the tools'](../tests/e2e/test_tools.py), over TLS.
- **The agents demo:** [demo.sh](../deploy/coder/demo.sh), with [a small workspace](../tests/e2e/workspace): a streamed request with a tool gets its answer, and the internet and Lemonade's pod stay out of reach.

- **Pull requests, on K3s and Windows:** `read`, `upgrade`, five `download-*` jobs (`upgrade`, `change`, `files`, `removal`, and `rollback`), and the demo, Open WebUI, and the dashboards: in one `apps` job on K3s, and on Windows in three, `apps-demo`, `apps-open-webui`, and `apps-dashboards`.
- **Pull requests, on several hosts in k3d:** `tests`, `upgrade`, and `apps`: the demo and the playbook's check of zot.
- **Pull requests, on kind, k0s, minikube, RKE2, and kubeadm:** one `smoke` job: the NetworkPolicy check, the demo, and the tests marked `smoke`.
- **[Nightly](workflows/nightly.yml), on `main`, on every cluster:** all of it, and half an hour of fuzzing per target. A failure opens an issue labeled `nightly`, or comments on the open one.

Each cluster also checks:

- **K3s:** the gateway through K3s's load balancer, the tests marked `slow`, which download more than 1 GB, and the tests after an upgrade from the latest release. Then it rolls back, upgrades, uninstalls, and reinstalls: the model stays on its volume, and the keys until the uninstall.
- **kind:** cert-manager's certificate for the gateway.
- **k0s:** a namespace admin's install, as [Install as a namespace admin](../docs/playbooks/other-distributions.md#install-as-a-namespace-admin) says.
- **Several hosts:** only the `llamacpp` engines' tests, and the [playbook](../docs/playbooks/several-hosts.md)'s registry certificate, registries.yaml, and zot.
- **Windows:** every engine but Kokoro, the largest, and Claude Code's MCP server, through [Give keys shared tools](../docs/playbooks/shared-tools.md#turn-tools-on).
- **Open WebUI, on K3s and Windows:** installed as [Connect apps](../docs/playbooks/connect-apps.md#open-webui) says, it answers, and after `l8s key rotate` the old key fails. On K3s, its pod reaches the gateway, but not the internet or Lemonade's pod.
- **The dashboards, on K3s and Windows:** the [dashboards playbook](../docs/playbooks/dashboards.md)'s install, as written. Every query must answer, and Prometheus must list exactly the alerts the playbook names.

The first 10 failures show on the run's page, readable signed out, with anything like a key redacted.

### The install steps as written

Lint fails unless a job runs each bash block in the README and `docs/`, and each PowerShell block, through [docs-blocks.py](scripts/docs-blocks.py), or [docs-blocks-exempt.toml](docs-blocks-exempt.toml) says why not, such as a GPU or a change to the host. Windows jobs run PowerShell blocks in Windows PowerShell 5.1, with Windows' own curl.

These jobs run steps as written, with the pull request's chart and CLI, checking the model's answer:

- **[Quickstart](../docs/playbooks/quickstart.md):** on K3s, and in PowerShell in Rancher Desktop. Then [Lemonade on Kubernetes](../docs/playbooks/lemonade-on-kubernetes.md)'s key and no-gateway steps on both, and on K3s the models and troubleshooting playbooks' checks.
- **[Run it from a clone](#run-it-from-a-clone):** its Windows steps, nightly only, since it builds uncached.
- **[The demo playbook](../docs/playbooks/run-the-demo.md):** on kind, then the [agents playbook](../docs/playbooks/agents-with-coder.md)'s Give a person an agent and Uninstall.
- **[The upgrade playbook](../docs/playbooks/upgrade.md#upgrade-in-place):** its in-place steps, in PowerShell, from the latest release.
- **Several hosts:** the playbook's [Set up the hosts](../docs/playbooks/several-hosts.md#set-up-the-hosts), steps 1 to 4, on hosts in containers, one behind ufw.
- **[The blueprints](../docs/playbooks/blueprints/README.md#the-blueprints):** on kind, with a small model, in bash, then in PowerShell 7 on Linux, checked with bob's key. Pull requests run MRI analysis, agentic RAG, AutoGen Studio, and chat; the other eight run nightly.

### The build, and its cache

One job builds the images and the CLI for Linux and Windows. The gateway's [Dockerfile](../crates/Dockerfile) compiles the crates' dependencies in a layer of their own, cached from main's last build. Pull requests only read that cache, a run started by hand on a branch keeps its own, and releases use none. Install jobs, but the Quickstart's Linux one, wait for the build, lint, Helm 3's chart check, and the comment check.

### The release's dry run

Each pull request runs the [Release](workflows/release.yml) workflow's dry run, which publishes nothing. It builds the gateway's and the docs fetcher's images, for amd64 and arm64, the CLI for Linux, macOS, and Windows, and the third-party notices twice, on different runners, and they must match byte for byte. Then it runs each CLI on its platform.

### Every day, and every week

Daily, and when `main`'s values.yaml or the chart's test values change, [a scan](workflows/scan.yml) runs Trivy on every image the chart runs, and the latest release's. It lists fixable HIGH and CRITICAL vulnerabilities on the **Security** tab, and those [trivyignore.yaml](trivyignore.yaml) doesn't list in an issue labeled `image-scan`. Within a week, bump the image, or add a trivyignore.yaml entry with a statement and an `expired_at` about 30 days out. Past that, the scan fails.

A pull request fails only on what it adds, compared with `main`'s images. Main's pushes and the nightly run fail on any in the images CI builds, and a release on every finding, with no trivyignore.yaml.

Weekly and on each push to `main`, [OpenSSF Scorecard](workflows/scorecard.yml) scores the supply chain for the README's badge.

## Pinned versions

- **Dependabot:** the actions; the test requirements and the docs fetcher's; the Rust crates and toolchain; the base images in crates, deploy/coder/claude-code, deploy/docs-fetch, and tests/e2e/workspace; [Open WebUI's](../deploy/open-webui/values.yaml) image; Lemonade's image in [values.yaml](../deploy/chart/lemonnetes/values.yaml), with [the catalog](#the-catalogs-push); [the pins file](pins/Dockerfile), with kind, K3s, and k0s held to patch releases; and the agents template's Terraform providers.
- **Dependabot, then by hand:** zot's chart, in [Chart.yaml](../deploy/chart/lemonnetes/Chart.yaml): run `helm dependency update deploy/chart/lemonnetes`, and update [about.hbs](../crates/about.hbs). Coder's image, in the pins file: copy its tag and digest to [deploy/coder/values.yaml](../deploy/coder/values.yaml), and its chart's version to [demo.sh](../deploy/coder/demo.sh). The blueprints' base images: a bump changes the blueprint's image digest, so Blueprint images fails, with an annotation naming the new digest; set it in both of the playbook's build steps, bash and PowerShell, and push to Dependabot's branch.
- **By hand:**
  - **In [check.yml](workflows/check.yml) and [scan.yml](workflows/scan.yml):** every version and commit but the actions', such as Helm, ruff, cargo-deny, and the schema catalog's.
  - **In [release.yml](workflows/release.yml):** Helm, Xcode, cargo-deny, nfpm, cosign, Artifact Hub's ah, and krew and Scoop's installer.
  - **In [install.rs](../crates/cli/src/install.rs):** `HELM_MINIMUM`, the oldest Helm `l8s` takes, with the requirements in the [Quickstart](../docs/playbooks/quickstart.md) and [the playbook](../docs/playbooks/lemonade-on-kubernetes.md#requirements).
  - **In the gateway's [Dockerfile](../crates/Dockerfile):** Rust's version, with each bump of rust-toolchain.toml; zig, cargo-zigbuild, cargo-auditable, and cargo-about.
  - **In the agents workspace's [Dockerfile](../deploy/coder/claude-code/Dockerfile):** Helm, typos, Claude Code, and the Debian snapshot, which the [test workspace's](../tests/e2e/workspace/Dockerfile) matches.
  - **In the slim Lemonade image's [Dockerfile](../deploy/lemonade/Dockerfile):** `SNAPSHOT`, Debian's archive date, once Debian fixes a HIGH or CRITICAL vulnerability; the Mesa source RADV is built from; and [its sources.txt](../deploy/lemonade/sources.txt). Dependabot moves its `FROM` images.
  - **In each blueprint's image folder, under [deploy/blueprints](../deploy/blueprints):** the base images' tags; the Debian snapshot, once Debian fixes a HIGH or CRITICAL vulnerability; and the Python requirements and npm lockfiles, made as each Dockerfile's comment says. Dependabot moves the base images' digests.
  - **In [sources.txt](../deploy/docs-fetch/sources.txt):** the sources of the docs fetcher's copyleft code, with each change of its lxml or base image.
  - **Elsewhere:** the versions in [cluster.sh](scripts/cluster.sh), the [end-to-end action](actions/e2e-cpu/action.yml), [install.rs](../crates/cli/src/install.rs), the README, and the playbooks, and the images in [deploy/monitoring](../deploy/monitoring) and the blueprints' manifests and chart values.

A pin by hand changes with its checksum or digest. A new Rust, zig, MinGW-w64, or GCC also updates [about.hbs](../crates/about.hbs). Keep kind, the schema check, and the chart's `kubeVersion` on the oldest supported Kubernetes.

Admins release from the browser, as [RELEASING.md](RELEASING.md) describes. Every pull request checks that the chart's version is a release's, `0.MINOR.PATCH-alpha.N` with N rising from 1, or `0.MINOR.PATCH` after the alphas, no earlier than the latest release, and that the README and the playbooks use it everywhere.

### The catalog's push

The [Catalog](workflows/catalog.yml) workflow pushes a Lemonade bump's catalog and record to Dependabot's pull request, from a job that refuses any branch outside `dependabot/`. A separate job without write access runs `catalog.py`. Someone with write access then starts the held checks with **Approve workflows to run**. Dependabot stops rebasing the pull request, so comment `@dependabot recreate` to start over. To write the catalog yourself, run `python3 .github/scripts/catalog.py`, and commit catalog.yaml and catalog-inputs.json.

[catalog-pins.py](scripts/catalog-pins.py) checks each new or changed pin against Hugging Face, and lists its commit, author, and date for the review. A new SHA-256 for a file the catalog already pins fails unless a maintainer adds it to [catalog-reuploads.txt](catalog-reuploads.txt), with why, after checking the uploader's note.

## Labels

Issues are labeled as Lemonade's are.

- **Kind and area:** `bug`, `enhancement`, or `documentation` from the issue forms; `area::chart`, `area::gateway`, `area::cli`, `area::control`, `area::tools`, `area::agents`, or `area::ci` from a pull request's files.
- **Size:** `size::small`, 4 hours or less; `size::medium`, 1 to 2 days; or `size::large`, 2 to 5 days.
- **`good first issue`** needs no GPU, and its mentoring note names the files, the check, and the maintainer to ask. **`rfc:open-for-comment`** marks a design issue, open for discussion. **`help wanted`** asks for outside experience or hardware, and **`blocked`** waits on upstream.
- **`breaking`,** when an upgrade needs a step, and **`security`** place a pull request in the release notes.

## License

What you contribute is licensed under [Apache-2.0](../LICENSE), as section 5 of the license sets out. There's no sign-off or contributor agreement, and new files need no license header.
