# Troubleshooting and questions

## Errors from the gateway

An error's `error.code` says why. On `/v1/messages`, the error has Anthropic's shape, and `error.message` starts with the code. Other codes, such as `model_load_error`, are Lemonade's own.

| Status | Codes | What to do |
| --- | --- | --- |
| 401 | `invalid_api_key` | Send the key as `Authorization: Bearer <key>` or `x-api-key: <key>`. Missing, closed, and expired keys get this, and so do deleted Users' keys. The gateway's log says which. Issue a new key |
| 403 | `no_deployment_for_label`, `label_exceeds_clearance` | No engine serves that model for the key's exact tags, or the tags exceed the User's clearance. Add an engine, or issue a key with the right tags |
| 403 | `unknown_deployment`, `deployment_serves_other_label`, `deployment_serves_other_model`, `request_cut` | The engine was deleted, replaced, or retagged during the request, as by an upgrade that changes `engines`. An answer not yet streamed is withheld. Retry |
| 400 | `operator_field`, `stored_state`, `unsupported_input`, `missing_model`, `invalid_model`, `invalid_json`, `invalid_body`, `duplicate_field`, `too_many_fields`, `nesting_too_deep` | Fix the field the message names. A body has each field once, at most 128 fields, and arrays and objects nested at most 64 deep |
| 400 | `field_not_served`, `invalid_form` | On `/v1/embeddings`, `/v1/rerank`, `/v1/audio/transcriptions`, `/v1/audio/speech`, and `/v1/images/generations`, send only the fields the message lists. Send speech to text as `multipart/form-data`, with the audio as `file` |
| 400 | `field_out_of_range` | Chat: one answer a request, with at most 20 alternatives per token. Images: one a request, of at most 1024x1024 pixels, such as 1024x576, its sides multiples of 64, in 1 to 50 steps. Speech: at most 4,096 characters, at a speed from 0.25 to 4. Send each field as the number or text it is |
| 400 | `prompt_control` | Take `sd_cpp_extra_args` out of the image's prompt. It would set stable-diffusion.cpp's settings past the gateway's bounds |
| 400 | `system_role` | On `/v1/messages`, put system text in the top-level `system` field, not `messages`. Claude Code's retry does this itself |
| 404 | `route_not_served` | The gateway doesn't serve that path. The message lists the paths it does |
| 405 | `method_not_allowed` | Send `/v1/models` as GET, `/mcp` as POST or DELETE, and other paths as POST |
| 408, 413 | `body_timeout`, `body_too_large` | Send the body within 30 seconds, and under 16 MiB |
| 429 | `engine_busy` | The engine has `engineParallel` requests running and 32 waiting, or one waited `gateway.slotWaitSeconds`, 300 by default. Retry after `Retry-After: 1` |
| 429 | `key_bodies_busy` | The key is sending 32 MiB of request bodies, a quarter of the gateway's budget, or 16 at once. Retry after `Retry-After: 1` |
| 503 | `gateway_busy` | The gateway holds 128 MiB of request bodies, each counted twice: as read, and as sent on. Retry after `Retry-After: 1` |
| 502 | `engine_unreachable`, `engine_timeout`, `engine_answer_truncated` | Lemonade stopped or hung. `l8s logs` shows why. `engine_answer_truncated` can also mean a JSON answer that isn't streamed passed 8 MiB. Ask for less at once |
| 502 | `engine_misconfigured` | Lemonade refused the gateway's key, or didn't know the engine. After replacing Lemonade's keys, restart the gateway. See `l8s logs gateway` |
| 503 | `deployment_not_ready`, `node_not_ready`, `not_ready`, `unavailable` | The engine or the gateway is starting or stopped. Retry after `Retry-After: 5`. `l8s status` shows each engine's readiness, and why |
| 200 on `/mcp` | `unknown_tool`, `tool_serves_other_label`, `internet_tool_public_only` | A JSON-RPC error that starts with the code. The Tool doesn't exist or is refused, isn't approved for one of the key's tags, or reaches the internet and the key has tags. `kubectl -n lemonade get tools` shows Tools' tags |
| 400 on `/mcp` | `batch_not_served`, `method_not_served`, `invalid_message` | Send one JSON-RPC message per request, with a method the message lists |
| 404, 503 on `/mcp` | `tools_not_enabled`, `no_tools` | [Turn tools on](shared-tools.md#turn-tools-on). Or no Tool is served yet, as `kubectl -n lemonade get tools` shows. A 503 says `Retry-After: 5` |
| 200 on `/mcp` | `too_many_tool_calls` | The key has 2 tool calls running. The call comes back as the tool's own error, with `isError` true, saying so. Try again once one ends. The gateway's metrics count it under this code |
| 403, 404 on `/mcp` | `session_of_another_key`, `session_not_found` | An MCP session belongs to the key that began it. It ends after 30 minutes unused, or at a gateway restart. Begin another |
| 502 on `/mcp` | `tools_unreachable`, `tools_timeout` | agentgateway didn't answer. `kubectl -n lemonade logs deploy/lemonade-agentgateway` shows why |
| 500 | `unknown_request`, `request_not_unstarted`, `request_not_started` | A gateway bug. Retry, then report it with `l8s logs gateway` |

## Problems and fixes

**Apps fail with an expired certificate.** `l8s status` shows when the gateway's certificate expires. Upgrade to get a new one:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values
```

Then give apps the new certificate, as [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 5 does.

**Every request gets 503 `unavailable` after the API server's address changed.** DHCP can change a host's address. The chart reads the API server's address at each install and upgrade, for its NetworkPolicies. With its own certificate, it reads the node's addresses too. Upgrade:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values
```

If the certificate changed, give apps the new one, as [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 5 does. A fixed address avoids this.

**The pod stays Pending.** `l8s status` shows why. `Insufficient amd.com/gpu` means no device plugin offers the GPU. Check that the plugin runs, and that the node offers the GPU:

```bash
kubectl -n kube-system get pods
kubectl get node -o jsonpath='{.items[0].status.allocatable}'
```

**An install, upgrade, or rollback fails on a hook, and Lemonade stays stopped.** `l8s logs download` says why. [Declare models](models.md#declare-models) covers each failure. A model also fails to import if its recipe needs a device the Job lacks, such as `flm` without an NPU. The Job retries failures twice, within Helm's `--timeout`, except a pin's. Fix the values and upgrade again. Or roll back, which downloads the previous models and starts Lemonade:

```bash
helm -n lemonade rollback lemonade
```

A failed `lemonade-stop` Job's log says why Lemonade didn't stop.

**Lemonade says it's in offline mode.** It serves only declared models, and refuses `lemonade pull`. [Declare the model](models.md#declare-models).

**`helm install --wait` fails with "PVC is not Bound".** Install without `--wait`, `--rollback-on-failure`, or `--atomic`, then upgrade:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values
```

On K3s's and kind's default storage, a volume binds when a pod first uses it. That pod is the download Job, which Helm starts only after it stops waiting.

**`helm install` stops with "Set deviceGroups".** The pod needs the host groups that open the GPU's device files. Pass `--set "deviceGroups={$(getent group render | cut -d: -f3)}"`.

**`helm install` or `helm upgrade` stops with "chart requires kubeVersion".** Lemonnetes needs Kubernetes 1.35 or newer, and `kubectl version` shows yours. Upgrade the cluster one minor version at a time. For K3s, rerun its install script with a newer `INSTALL_K3S_VERSION`, as [Set up the hosts](several-hosts.md#set-up-the-hosts) step 3 does.

**The download Job fails with "Couldn't resolve host name".** Pods can't resolve names, even if the host can. Check:

```bash
kubectl run dns-check --rm -i --restart=Never --image=busybox:1.37 -- nslookup huggingface.co
```

If some of the host's DNS servers don't answer, point K3s at one that does. `resolvectl status` lists them. Put its address in `dns`:

```bash
dns="<a DNS server that answers>"
echo "nameserver $dns" | sudo tee /etc/rancher/k3s/resolv.conf
echo "resolv-conf: /etc/rancher/k3s/resolv.conf" | sudo tee -a /etc/rancher/k3s/config.yaml
sudo systemctl restart k3s
kubectl -n kube-system rollout restart deploy/coredns
```

**The port-forward fails.** Another program holds port 13308. Forward another local port, and use it in the URL:

```bash
l8s forward --port 13309
```

**Apps get "connection refused" after an upgrade or restart, without the gateway.** The port-forward ended with the old pod. Start it again.

**A small model takes most of the GPU's memory.** Lemonade sizes the context itself. On a Strix Halo, Qwen3-4B-Instruct-2507 got 262,144 tokens and about 39 GiB, against under 4 GiB with `--ctx-size 8192`. To try a size first:

```bash
l8s models load Qwen3-4B-Instruct-2507 --ctx-size 8192
```

To keep it, set an engine's `ctxSize`, or set the size for every model in a values file, such as `ctx.yaml`:

```yaml
settings:
  ctx_size: 8192
```

```bash
l8s install --values ctx.yaml
```

**The pod restarts when it loads a model.** If `l8s status` shows `last ended OOMKilled`, Lemonade sized the context from the host's memory, past the pod's memory limit or a containerized node's, such as minikube's. Set a smaller one, such as `ctx_size: 8192` under `settings`, with `l8s install --values`.

**A model runs on the CPU, though the host has a GPU.** With `backend=auto`, Lemonade picks the best llama.cpp build on the volume. The download Job adds one only when there's none, so a CPU build, once alone there, stays in use. Set the backend, and give the pod the GPU again if needed, in a values file such as `gpu.yaml`:

```yaml
backend: vulkan
devices:
  amd.com/gpu: 1
```

```bash
l8s install --values gpu.yaml
```

**After a reboot, a Lemonade pod shows `UnexpectedAdmissionError`.** The kubelet admitted it before AMD's device plugin offered the GPU again. A replacement pod runs. Remove the failed one:

```bash
kubectl -n lemonade delete pod --field-selector=status.phase=Failed
```

**The GPU's memory stays taken after `sudo systemctl stop k3s`.** Stopping K3s leaves its pods running, engines included. Stop them, and keep the cluster's data:

```bash
sudo /usr/local/bin/k3s-killall.sh
```

**`kubectl` says K3s's certificate has expired.** K3s's certificates last a year. K3s renews them only when it starts within 120 days of their end. So restart it in that window each year, with `sudo systemctl restart k3s`.

**The host's disk fills up.** K3s keeps the volume on the host's disk, under `/var/lib/rancher/k3s/storage` by default, with its size unenforced. Remove unneeded models from `models` and upgrade. Or install K3s with `--default-local-storage-path` on a larger disk.

## Questions

**How safe is it?** With the gateway, [security.md](../security.md) says what Lemonnetes protects, and what it doesn't. Without the gateway, only the host reaches Lemonade. There's no TLS, and one shared key, which every request but the liveness check needs. The key can't change Lemonade's settings. With the pinned Lemonade release, though, it can load and delete models, read Lemonade's log, slots, and latest token counts, and erase slots. Every `llamacpp` model runs with `--cache-ram 0` without the gateway too. So llama-server's host-memory cache can't carry one conversation's content into another ([why](../design.md#llamacpps-host-memory-cache-off)). Conversations still share the engine's slots, and their timing.

**Does it work with other GPUs, or with NPUs?** The chart requests any device a device plugin offers, through `devices`. [The hardware](../design.md#the-hardware) lists what's tested. `flm` models on the NPU are accepted but untested ([why](../design.md#every-recipe-lemonade-serves-on-linux)).

**Why Kubernetes instead of Lemonade on its own?** For one person on one host, Lemonade alone takes fewer steps. Lemonnetes adds Kubernetes's management. With the gateway, it adds HTTPS, a key per person, an engine per set of data tags, and several hosts behind one URL ([compared](lemonade-on-kubernetes.md#how-it-compares-with-lemonade-on-its-own)).
