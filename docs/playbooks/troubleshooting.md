# Troubleshooting and questions

## Errors from the gateway

An error's `error.code` says why. On `/v1/messages`, the error has Anthropic's shape, and `error.message` starts with the code. Other codes, such as `model_load_error`, are Lemonade's own.

| Status | Codes | What to do |
| --- | --- | --- |
| 401 | `invalid_api_key` | Send the key as `Authorization: Bearer <key>` or `x-api-key: <key>`. Missing, closed, and expired keys, and deleted Users', get this. The gateway's log says which. Issue a new key |
| 403 | `no_deployment_for_label`, `label_exceeds_clearance` | No engine serves that model for the key's exact tags, or the tags exceed the User's clearance. Add an engine, or issue a key with the right tags |
| 403 | `unknown_deployment`, `deployment_serves_other_label`, `deployment_serves_other_model`, `request_cut` | The engine was deleted before the request started, as by an upgrade that changes `engines`; or during it, the engine was retagged, its Model created again, or its Node replaced, which withholds an answer not yet streamed. Retry |
| 400 | `operator_field`, `stored_state`, `unsupported_input`, `missing_model`, `invalid_model`, `invalid_json`, `invalid_body`, `duplicate_field`, `too_many_fields`, `nesting_too_deep` | Fix the field the message names. A body has each field once, at most 128, arrays and objects nested at most 64 deep, and at most 10,000 tools, allowed tools, or system blocks |
| 400 | `field_not_served`, `invalid_form` | On `/v1/embeddings`, `/v1/rerank`, `/v1/audio/transcriptions`, `/v1/audio/speech`, and `/v1/images/generations`, send only the fields the message lists. Send speech to text as `multipart/form-data`, with the audio as `file` |
| 400 | `field_out_of_range` | Chat: one answer a request, with at most 20 alternatives per token. Images: one a request, at most 1024x1024 pixels, its sides multiples of 64, in 1 to 50 steps. Speech: at most 4,096 characters, at a speed from 0.25 to 4. Send each field as the number or text it is |
| 400 | `prompt_control` | Take `sd_cpp_extra_args` out of the image's prompt. It would set stable-diffusion.cpp's settings past the gateway's bounds |
| 400 | `system_role` | On `/v1/messages`, put system text in the top-level `system` field, not `messages`. Claude Code's retry does this itself |
| 400 | none, and no body | The request isn't HTTP the gateway can read, such as a header line with a stray carriage return or a byte order mark. Fix how the client writes its headers. The gateway's log says why, at warn |
| 404 | `route_not_served` | The gateway doesn't serve that path. The message lists those it does |
| 404 | `model_not_found` | `/v1/models/{id}` names no model the key's tags may use. `/v1/models` lists those |
| 405 | `method_not_allowed` | Send `/v1/models` as GET, `/mcp` as POST or DELETE, and other paths as POST |
| 408, 413 | `body_timeout`, `body_too_large` | Send the body within 30 seconds, and under 16 MiB |
| 429 | `engine_busy` | The model's engine at the key's label has `engineParallel` requests running and 32 waiting, this one waited `gateway.slotWaitSeconds`, 300 by default, or the requests waiting at the key's label hold 32 MiB, a quarter of the gateway's body budget. Retry after `Retry-After: 1` |
| 429 | `user_bodies_busy` | The key's person is sending 32 MiB of request bodies across their keys, a quarter of the gateway's budget, or 16 at once. Retry after `Retry-After: 1` |
| 503 | `gateway_busy` | The gateway holds 128 MiB of request bodies, each counted at twice its length while read, then at the size sent on. Retry after `Retry-After: 1` |
| 502 | `engine_unreachable`, `engine_timeout`, `engine_answer_truncated`, `engine_answer_unreadable` | Lemonade stopped or hung. `l8s logs` shows why. `engine_answer_truncated` also means an unstreamed JSON answer passed 8 MiB. Ask for less at once. `engine_answer_unreadable` means the engine answered JSON the gateway can't read, such as a field named twice |
| Lemonade's status | `engine_error` | Lemonade answered a failure with no JSON body to say why, such as an empty one. The status is Lemonade's, and the audit records a failed request, not a refusal. `l8s logs` shows why |
| 502 | `engine_misconfigured` | Lemonade refused the gateway's key, or didn't know the engine. After replacing Lemonade's keys, restart the gateway. See `l8s logs gateway` |
| 503 | `deployment_not_ready`, `node_not_ready`, `not_ready`, `unavailable` | The engine or gateway is starting or stopped; a `not_ready` request already waited `gateway.holdSeconds`, 120 by default. Retry after `Retry-After: 5`. `l8s status` shows each engine's readiness, and why |
| 200 on `/mcp` | `unknown_tool`, `tool_serves_other_label`, `internet_tool_public_only` | A JSON-RPC error starting with the code. The Tool doesn't exist or is refused, isn't approved for one of the key's tags, or reaches the internet and the key has tags. `kubectl -n lemonade get tools` shows Tools' tags |
| 400 on `/mcp` | `batch_not_served`, `method_not_served`, `invalid_message` | Send one JSON-RPC message per request, with a method the message lists |
| 404, 503 on `/mcp` | `tools_not_enabled`, `no_tools` | [Turn tools on](shared-tools.md#turn-tools-on). Or no Tool is served yet, as `kubectl -n lemonade get tools` shows. A 503 says `Retry-After: 5` |
| 200 on `/mcp` | `too_many_tool_calls` | The key has 2 tool calls running. The call comes back as the tool's own error, `isError` true. Try again once one ends. The gateway's metrics count it under this code |
| 403, 404 on `/mcp` | `session_of_another_key`, `session_not_found` | An MCP session belongs to the key that began it. It ends after 30 minutes unused, or at a gateway restart. Begin another |
| 502 on `/mcp` | `tools_unreachable`, `tools_timeout` | agentgateway didn't answer. `kubectl -n lemonade logs deploy/lemonade-agentgateway` shows why |
| 500 | `internal_error`, `unknown_request`, `request_not_unstarted`, `request_not_started` | A gateway bug. Retry, then report it with `l8s logs gateway` |

## Problems and fixes

**Apps fail with an expired certificate.** `l8s status` shows when it expires. Upgrade for a new one:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values
```

Then give apps the new one ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 5).

**An app in a namespace `l8s connect` set up fails to verify the gateway's certificate.** The certificate reaches only pods made after `l8s connect`, in containers that don't set `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, or `NODE_EXTRA_CA_CERTS` themselves. Restart the app's pods, and after the gateway's certificate changes, run `l8s connect` again first. An app that reads none of them needs `/etc/l8s-ca-bundle/ca.crt` in its own CA setting.

**Every request gets 503 `unavailable` after the API server's address changed.** DHCP can change a host's. The chart reads that address at each install and upgrade, for its NetworkPolicies, and with its own certificate, the node's addresses too. Upgrade:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values
```

If the certificate changed, give apps the new one ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 5). A fixed address avoids this.

**The pod stays Pending.** `l8s status` shows why. `Insufficient amd.com/gpu` means no device plugin offers the GPU. Check that the plugin runs, and the node offers it:

```bash
kubectl -n kube-system get pods
kubectl get node -o jsonpath='{.items[0].status.allocatable}'
```

**An install, upgrade, or rollback fails on a hook.** `l8s logs download` says why. Lemonade keeps serving the previous models, unless the upgrade stopped it to install engine builds that need its devices. When `l8s install --values` or `l8s models add` upgrades, l8s prints the download Job's failing lines, such as a file that differs from its pin, then rolls back to the last revision that deployed, so Lemonade serves its models again; if that rollback fails too, it says so and prints the rollback to run. It finds the revision its upgrade made among the release's Secrets, Helm's default storage; with `HELM_DRIVER` set to `configmap` or `sql`, it finds none, and rolls nothing back. If another operation has made a newer revision since, it rolls nothing back either, since `helm rollback` acts on the newest. It reads the history again just before it rolls back, and Helm refuses a rollback while another operation's revision is pending, but an upgrade that starts and finishes between that read and the rollback is undone by it. [Declare models](models.md#declare-models) covers each failure. A model also fails to import if its recipe needs a device the Job lacks, such as `flm` without an NPU. The Job retries failures twice, within Helm's `--timeout`, except a pin's. Fix the values and upgrade again. Or roll back to the revision before the failed one, which downloads the previous models and starts Lemonade. `helm history` lists the revisions; with `3` before a failed `4`:

```bash
helm -n lemonade history lemonade
helm -n lemonade rollback lemonade 3
```

`helm rollback` without a revision fails after a failed upgrade on Helm 3 and on Helm 4 before 4.2.0; name the revision.

With Helm 4, `--rollback-on-failure`, Helm 3's `--atomic`, rolls a failed upgrade back by itself, as `l8s install` does, though the rollback's download Job replaces the failed one and its log. It worked with Helm 4.3.2; with 4.1.4, its rollback failed too.

A failed `lemonade-stop` Job's log says why.

**`helm rollback --wait` to a revision a chart before 0.2.0 made times out with "Service lemonade-lemonade has no ready endpoint".** That revision leaves Lemonade stopped until a Job that runs after Helm's wait starts it. Roll back to it without `--wait`, which ends with Lemonade serving.

**Lemonade says it's in offline mode.** It serves only declared models, and refuses `lemonade pull`. [Declare the model](models.md#declare-models).

**`helm install --wait` fails with "PVC is not Bound", or times out waiting for the models' volume or a ModelDeployment.** With several hosts, Helm 3, or a chart before 0.2.0, an install's download runs only after Helm stops waiting, and on K3s's and kind's default storage, a volume binds when a pod first uses it. Install without `--wait`, `--rollback-on-failure`, or `--atomic`, then upgrade:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values
```

**`helm install` stops with "Set deviceGroups".** Pass the host groups that open the GPU's device files: `--set "deviceGroups={$(getent group render | cut -d: -f3)}"`.

**`helm install` or `helm upgrade` stops with "chart requires kubeVersion".** Lemonnetes needs Kubernetes 1.36 or newer (`kubectl version`). Upgrade the cluster one minor version at a time, the K3s server first, then each other host to the server's version. K3s's install script writes K3s's service anew from what it's given, so give it each host's settings, or it drops them, the audit log and the rest of the [hardening](../security.md#the-clusters-own-hardening) among them:

- Where `l8s install` installed K3s, run a newer release's `l8s install` again, with the options you installed with. It installs the K3s that release pins, with the same settings. On a server with [several hosts](several-hosts.md), `l8s install` with no options only upgrades the release for its hosts, leaving K3s as it is, so give it an install option, such as `--cpu` or `--device-groups`.
- Where the several-hosts playbook installed it, rerun K3s's install script with a newer `INSTALL_K3S_VERSION` ([Set up the hosts](several-hosts.md#set-up-the-hosts) step 3). The config file keeps the settings.
- On a host `l8s join` added, rerun the script with the agent's command line from its service, and its server and token from the service's environment file:

  ```bash
  version=v1.37.2+k3s1  # the K3s server's version
  curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o k3s-install.sh https://raw.githubusercontent.com/k3s-io/k3s/$version/install.sh
  exec=$(systemctl show k3s-agent -p ExecStart --value | sed -E 's/.*argv\[\]=[^ ]+ (.*) ; ignore_errors=.*/\1/')
  sudo sh -c 'set -a; . /etc/systemd/system/k3s-agent.service.env; INSTALL_K3S_VERSION=$1 INSTALL_K3S_EXEC=$2 sh k3s-install.sh' sh "$version" "$exec"
  ```

**`l8s join` stops with "K3s's agent hasn't joined, and keeps trying".** The message names the log that says why, such as a join token that expired, or port 6443 closed between the hosts. The agent keeps trying, so once the port opens, the host joins. For an expired token, remove K3s as `l8s join` says when run again, make a new token on the K3s server, and join again.

**The download Job fails with "Couldn't resolve host name".** Pods can't resolve names, even if the host can. Check, with a pod restricted Pod Security admits:

```bash
kubectl run dns-check --restart=Never --override-type=strategic --image=docker.io/library/busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec --overrides='{"spec":{"securityContext":{"runAsNonRoot":true,"runAsUser":65534,"seccompProfile":{"type":"RuntimeDefault"}},"containers":[{"name":"dns-check","securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}}]}}' -- nslookup huggingface.co
kubectl wait --for=jsonpath='{.status.containerStatuses[0].state.terminated}' pod/dns-check --timeout=2m
kubectl logs dns-check
kubectl delete pod dns-check
```

If some of the host's DNS servers, from `resolvectl status`, don't answer, point K3s at one that does, in `dns`:

```bash
dns="<a DNS server that answers>"
echo "nameserver $dns" | sudo tee /etc/rancher/k3s/resolv.conf
echo "resolv-conf: /etc/rancher/k3s/resolv.conf" | sudo tee -a /etc/rancher/k3s/config.yaml
sudo systemctl restart k3s
kubectl -n kube-system rollout restart deploy/coredns
```

**A computer on a VPN or Wi-Fi gets no replies from a host, SSH included.** Its address falls in a pod, Service, or Docker network on the host, which routes the replies there; `ip route` shows the host's routes. Move Docker's networks as [Keep Docker's networks off clients' addresses](several-hosts.md#keep-dockers-networks-off-clients-addresses) says. A cluster `l8s install --no-k3s` installed on keeps its own networks; `kubectl get servicecidr kubernetes` and `kubectl get nodes -o custom-columns=NODE:.metadata.name,PODS:.spec.podCIDRs` show them.

**The port-forward fails.** Another program holds port 13308. Forward another local port, and use it in the URL:

```bash
l8s forward --port 13309
```

**Apps get "connection refused" after an upgrade or restart, without the gateway.** The port-forward ended with the old pod. Start it again.

**Requests are slow, or get `engine_busy`.** `l8s status` shows each engine's running requests of its slots, those waiting, and its longest wait in 5 minutes. With every slot running and long waits, the engine is full: add one for that label on a host with free GPU memory, which status also shows ([Size engines](models.md#size-engines)).

**A small model takes most of the GPU's memory.** Lemonade sizes the context itself. On a Strix Halo, Qwen3-4B-Instruct-2507 got 262,144 tokens and about 39 GiB, against under 4 GiB with `--ctx-size 8192`. To try a size first:

```bash
l8s models load Qwen3-4B-Instruct-2507-GGUF --ctx-size 8192
```

To keep it, set an engine's `ctxSize`, or every model's size in a values file, such as `ctx.yaml`:

```yaml
settings:
  ctx_size: 8192
```

```bash
l8s install --values ctx.yaml
```

**The pod restarts when it loads a model.** If `l8s status` shows `last ended OOMKilled`, Lemonade sized the context from the host's memory, past the pod's memory limit or a containerized node's, such as minikube's. Set a smaller one, as `ctx.yaml` above does.

**A model runs on the CPU, though the host has a GPU.** With `backend=auto`, Lemonade picks the best llama.cpp build on the volume. The download Job adds one only when there's none, so a lone CPU build stays in use. Set the backend, and the pod's GPU if needed, in a values file such as `gpu.yaml`:

```yaml
backend: vulkan
devices:
  amd.com/gpu: 1
```

```bash
l8s install --values gpu.yaml
```

**An install or upgrade fails with "the engines on host … take … MiB of GPU memory, more than its gpuMemoryMiB".** The release is unchanged; [On a GPU](models.md#on-a-gpu) shows how each engine is counted, and how to fit them.

**After a reboot, a Lemonade pod shows `UnexpectedAdmissionError`.** The kubelet admitted it before AMD's device plugin offered the GPU again. A replacement pod runs. Remove the failed one:

```bash
kubectl -n lemonade delete pod --field-selector=status.phase=Failed
```

**The GPU's memory stays taken after `sudo systemctl stop k3s`.** Stopping K3s leaves its pods running, engines included. Stop them, keeping the cluster's data:

```bash
sudo /usr/local/bin/k3s-killall.sh
```

**`kubectl` says K3s's certificate has expired.** K3s's certificates last a year, and K3s renews them only when it starts within 120 days of their end, so run `sudo systemctl restart k3s` in that window each year.

**The host's disk fills up.** K3s keeps the volume under `/var/lib/rancher/k3s/storage` by default, its size unenforced. Remove unneeded models from `models` and upgrade. Or install K3s with `--default-local-storage-path` on a larger disk.

## Questions

**How safe is it?** With the gateway, [security.md](../security.md) says what's protected, and what isn't. Without it, only the host reaches Lemonade, with no TLS and one shared key, which every request but the liveness check needs. The key can't change Lemonade's settings, but with the pinned release, it can load and delete models, read Lemonade's log, slots, and latest token counts, and erase slots. Every `llamacpp` model runs with `--cache-ram 0` without the gateway too, so llama-server's host-memory cache carries nothing between conversations ([why](../design.md#llamacpps-host-memory-cache-off)). They still share the engine's slots, and their timing.

**Does it work with other GPUs, or with NPUs?** The chart requests any device a device plugin offers, through `devices`. [The hardware](../design.md#the-hardware) lists what's tested. `flm` models on the NPU are accepted but untested ([why](../design.md#the-recipes-the-chart-accepts)).

**Why Kubernetes instead of Lemonade on its own?** For one person on one host, Lemonade alone takes fewer steps. Lemonnetes adds Kubernetes's management, and with the gateway, HTTPS, a key per person, an engine per set of data tags, and several hosts behind one URL ([compared](lemonade-on-kubernetes.md#how-it-compares-with-lemonade-on-its-own)).
