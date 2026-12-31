# Troubleshooting and questions

Find a gateway error's code, or what you see, and its fix. `l8s status` and `l8s logs` often say why first. Fixes with `sudo` are for Linux hosts.

## Errors from the gateway

`error.code` says why; on `/v1/messages`, `error.message` starts with it. Other codes, such as `model_load_error`, are Lemonade's own. The answer's `x-request-id` header finds its request's audit lines, as their `trace_id`.

| Status | Codes | Cause and fix |
| --- | --- | --- |
| 401 | `invalid_api_key` | The key is missing, closed, or expired, or its User was deleted. Send it as `Authorization: Bearer <key>` or `x-api-key: <key>`, or issue a new one |
| 403 | `no_deployment_for_label`, `label_exceeds_clearance` | No engine serves that model at the key's exact tags, or the tags exceed the User's clearance. Add an engine, or issue a key with the right tags |
| 403 | `unknown_deployment`, `deployment_serves_other_label`, `deployment_serves_other_model`, `request_cut`, `node_not_trusted` | The engine was deleted, retagged, or replaced, as by an upgrade that changes `engines`, or its host stopped being trusted for the key's tags. Retry |
| 403 | `denied` | The key may not use that model. Use one that `/v1/models` lists |
| 400 | `operator_field`, `stored_state`, `unsupported_input`, `missing_model`, `invalid_model`, `invalid_class`, `invalid_json`, `invalid_body`, `duplicate_field`, `too_many_fields`, `nesting_too_deep` | Fix the field the message names. A body has each field once, at most 128, nested at most 64 deep |
| 400 | `field_not_served`, `invalid_form` | Send only the fields the message lists. Send speech to text as `multipart/form-data`, with the audio as `file` |
| 400 | `field_out_of_range` | Bring the field the message names into its range, as the number or text it is |
| 400 | `template_argument` | Send `chat_template_kwargs` only at the top level, with only `enable_thinking`, true or false. An operator sets a model's other chat template arguments in its `llamacpp_args` |
| 400 | `prompt_control` | Take `sd_cpp_extra_args` out of the image's prompt |
| 400 | `system_role` | On `/v1/messages`, put system text in the top-level `system` field, not `messages` |
| 400 | none, and no body | The gateway can't read the request as HTTP, as with a stray carriage return in a header |
| 404 | `route_not_served` | The gateway doesn't serve that path. The message lists those it does |
| 404 | `model_not_found` | `/v1/models/{id}` names no model the key's tags may use. `/v1/models` lists those |
| 405 | `method_not_allowed` | Send `/v1/models` as GET, `/mcp` as POST or DELETE, and other paths as POST |
| 408, 413 | `body_timeout`, `body_too_large` | Send the body within 30 seconds, and under 16 MiB |
| 429 | `user_bodies_busy` | The person's share of request bodies is full, across their keys ([bounds](../design.md#bounds-before-and-after-the-key)). Retry after `Retry-After` |
| 503 | `engine_busy`, `gateway_busy` | The engine's slots and queue are full, or the gateway's share of request bodies is ([bounds](../design.md#bounds-before-and-after-the-key)). Retry after `Retry-After` |
| 502, 504 | `engine_unreachable`, `engine_timeout`, `engine_answer_truncated`, `engine_answer_unreadable` | Lemonade stopped, hung (504), or answered what the gateway can't read, such as unstreamed JSON past 8 MiB. `l8s logs` shows why |
| Lemonade's status | `engine_error` | Lemonade answered a failure with no JSON body to say why. `l8s logs` shows why |
| 502 | `engine_misconfigured` | Lemonade refused the gateway's key, or didn't know the engine. After replacing Lemonade's keys, restart the gateway |
| 503 | `deployment_not_ready`, `node_not_ready`, `not_ready`, `unavailable` | The engine or gateway is starting or stopped. Retry after `Retry-After`; `l8s status` shows each engine's readiness, and why |
| 200 on `/mcp` | `unknown_tool`, `tool_serves_other_label`, `internet_tool_public_only` | A JSON-RPC error: the Tool doesn't exist, isn't approved for one of the key's tags, or reaches the internet and the key has tags. `kubectl -n lemonade get tools` shows Tools' tags |
| 400 on `/mcp` | `batch_not_served`, `method_not_served`, `invalid_message` | Send one JSON-RPC message per request, with a method the message lists |
| 404, 503 on `/mcp` | `tools_not_enabled`, `no_tools` | [Turn tools on](shared-tools.md#turn-tools-on), or wait for a Tool to be served |
| 200 on `/mcp` | `too_many_tool_calls` | The key has 2 tool calls running. Try again once one ends |
| 403 on `/mcp` | `origin_not_allowed` | The request carried an `Origin` header, as a page in a browser sends, and no browser's client is served. Call `/mcp` from an app |
| 403, 404 on `/mcp` | `session_of_another_key`, `session_not_found` | An MCP session belongs to the key that began it, and ends after 30 minutes unused, or at a gateway restart. Begin another |
| 502, 504 on `/mcp` | `tools_unreachable`, `tools_timeout` | agentgateway didn't answer, or not within 10 minutes. `kubectl -n lemonade logs deploy/lemonade-agentgateway` shows why |
| 500 | `internal_error`, `unknown_request`, `request_not_unstarted`, `request_not_started` | A gateway bug. Retry, then report it with `l8s logs gateway` |

## Problems and fixes

### Apps fail with an expired certificate

`l8s status` shows when it expires. With your own Secret, from `tls.existingSecret`, renew the certificate in it; the gateway serves the new one within minutes, with no restart. With cert-manager's, check the Certificate's events. With the chart's own, run `l8s install` again for a new one, repeating the host's flags you installed with, such as `--cpu`, `--no-k3s`, or `--no-panic-reboot`, but not `--model` or `--values`; with Helm alone, upgrade with `--reset-then-reuse-values`. Then give apps the new one ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 5).

### An app in a namespace `l8s connect` set up fails to verify the gateway's certificate

The certificate reaches only pods made after `l8s connect`, in containers that don't set their own TLS variables ([which](connect-apps.md#apps-in-the-cluster)). **Fix:** restart the app's pods. After the gateway's certificate changes, run `l8s connect` again first. An app that reads none of them needs `/etc/l8s-ca-bundle/ca.crt` in its own CA setting.

### Every request gets 503 `unavailable` after the API server's address changed

The chart reads the API server's address, and the node's for its own certificate, at each install and upgrade. DHCP can change them; a fixed address avoids this. **Fix:** run `l8s install` again, as for an expired certificate above, then, if the certificate changed, give apps the new one ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 5).

### The pod stays Pending

`l8s status` shows why. `Insufficient amd.com/gpu` means no device plugin offers the GPU. Check that the plugin runs, and the node offers it:

```bash
kubectl -n kube-system get pods
kubectl get node -o jsonpath='{.items[0].status.allocatable}'
```

`Insufficient memory`, while `kubectl -n lemonade describe pod` shows a Lemonade pod with `PodResizePending` and reason `Deferred`, means a resize of Lemonade's memory waits, and Kubernetes counts it as taken. Control takes such a resize back, unless it was down then. Run `kubectl -n lemonade delete pod <that pod>`; its Deployment makes it again at the memory it starts with.

### An install, upgrade, or rollback fails on a hook

`l8s logs download` says why, and [Declare models](models.md#declare-models) covers each failure. Lemonade keeps serving the previous models, unless the upgrade stopped it to install engine builds that need its devices.

`l8s install --values` and `l8s models add` run Helm with `--rollback-on-failure`, so Helm rolls back to the last revision that deployed, and l8s prints the download Job's failing lines.

**Fix:** fix the values and upgrade again. Or roll back to the revision before the failed one, which downloads the previous models and starts Lemonade. With `3` before a failed `4`:

```bash
helm -n lemonade history lemonade
helm -n lemonade rollback lemonade 3
```

Good to know:

- **Name the revision:** `helm rollback` without one fails after a failed upgrade on Helm 3, and on Helm 4 before 4.2.0.
- **The Job retries** failures twice, within Helm's `--timeout`, except a pin's. While it waits, `l8s install` says which try runs, such as `(try 2 of 3, after which Helm stops)`, and once Helm stops, it prints Lemonade's own error lines, such as an engine build's failed install, above l8s's line, and the `kubectl ... logs job/<release>-download` command that prints the whole log.
- **A recipe that needs a device the Job lacks,** such as `flm` without an NPU, fails to import.
- **A failed `lemonade-stop` Job's** log says why.

### `helm rollback --wait` times out with "Service lemonade-lemonade has no ready endpoint"

The first release's chart made that revision, which leaves Lemonade stopped until a Job that runs after Helm's wait starts it. **Fix:** roll back without `--wait`, which ends with Lemonade serving.

### `helm install --wait` fails with "PVC is not Bound", or times out on the models' volume or a ModelDeployment

With several hosts, Helm 3, or the first release's chart, an install's download runs only after Helm stops waiting. On K3s's and kind's default storage, a volume binds when a pod first uses it. **Fix:** install without `--wait`, `--rollback-on-failure`, or `--atomic`, then upgrade:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha.1 --reset-then-reuse-values
```

### `helm install` or `helm upgrade` stops with "chart requires kubeVersion"

Lemonnetes needs Kubernetes 1.36 or newer (`kubectl version`).

**Fix:** upgrade K3s one minor version at a time, the server first, then each other host to the server's version. Give K3s's install script each host's settings, or it drops them, the [hardening](../security.md#the-clusters-own-hardening) among them:

- **Where `l8s install` installed K3s,** run a newer release's `l8s install` with the options you installed with. On a server with [several hosts](several-hosts.md), give it at least one install option, such as `--cpu` or `--audit-days`: with none, it leaves K3s as it is.
- **Where the several-hosts playbook installed it,** rerun K3s's install script with a newer `INSTALL_K3S_VERSION` ([Set up the hosts](several-hosts.md#set-up-the-hosts) step 3).
- **On a host `l8s join` added,** rerun the script with the agent's command line and environment file:

  ```bash
  version=v1.37.2+k3s1  # the K3s server's version
  curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o k3s-install.sh https://raw.githubusercontent.com/k3s-io/k3s/$version/install.sh
  exec=$(systemctl show k3s-agent -p ExecStart --value | sed -E 's/.*argv\[\]=[^ ]+ (.*) ; ignore_errors=.*/\1/')
  sudo sh -c 'set -a; . /etc/systemd/system/k3s-agent.service.env; INSTALL_K3S_VERSION=$1 INSTALL_K3S_EXEC=$2 sh k3s-install.sh' sh "$version" "$exec"
  ```

### `l8s join` stops with "K3s's agent hasn't joined, and keeps trying"

The message names a log that says why, such as an expired join token, or port 6443 closed between the hosts. **Fix:** once the port opens, the host joins. For an expired token, run `l8s join` again and follow what it says, with a new token from the server.

### On a Mac, `l8s install` says "Rancher Desktop isn't installed"

`l8s install` runs Rancher Desktop's `rdctl` from your PATH, else from `~/.rd/bin`, else from the app in `/Applications` or `~/Applications`, and found none. **Fix:** run `brew install --cask rancher`, and run `l8s install` again, which starts it; you needn't open it first. Installed elsewhere, put its `rdctl` on your PATH.

### On a Mac, `l8s install` says "Rancher Desktop may be stuck starting"

Rancher Desktop sometimes hangs starting its virtual machine, and `l8s install` stops waiting after 6 minutes. `rdctl`'s output is in `~/.cache/l8s/rdctl-start.log`. **Fix:** quit Rancher Desktop, or run `rdctl shutdown`, and run `l8s install` again.

### `l8s install` says it "would change Rancher Desktop's settings"

`l8s install` starts Rancher Desktop's Kubernetes at the version CI tests, with the containerd engine, and refuses where Rancher Desktop runs another of either, since changing its Kubernetes can remove what runs there. **Fix:** run the `rdctl start` command the message gives, or set both in Rancher Desktop's **Preferences**, and run `l8s install` again. To keep Rancher Desktop as it is, run `l8s install --no-k3s --cpu`, which installs on its Kubernetes unchanged.

### On a Mac, `l8s install` says Lemonade's pod requests "more than the allocatable memory of any Node it may run on"

Rancher Desktop's Kubernetes runs in a virtual machine, and Lemonade's pod asks it for 6,704 MiB, more than the virtual machine may have. `l8s install` sizes the virtual machine only on Rancher Desktop's first start, and never changes one you set up, since resizing restarts what runs there. **Fix:** run the `rdctl start --virtual-machine.memory-in-gb=` command the message gives, with 10 GB on a 16 GB Mac and half the Mac's memory from 24 GB, which restarts the virtual machine and waits for it, or set it in Rancher Desktop's **Preferences**, **Virtual Machine**; then run `l8s install` again. If the virtual machine has that much already, the message says to serve a smaller model, such as `--model Qwen3-0.6B-GGUF`.

### On a Mac, macOS won't open `l8s`: Apple "could not verify" it, or "the developer cannot be verified"

The CLI isn't notarized yet, so macOS's Gatekeeper blocks a copy a browser downloaded; Homebrew's and curl's copies run. **Fix:** clear the browser's mark with `sudo xattr -d com.apple.quarantine /usr/local/bin/l8s`, at the path you put it, or get it with Homebrew or curl, as the [Quickstart](quickstart.md#on-a-mac) does.

### The download Job fails with "Couldn't resolve host name"

Pods can't resolve names, even if the host can. Check from a pod:

```bash
kubectl run dns-check --restart=Never --override-type=strategic --image=docker.io/library/busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec --overrides='{"spec":{"securityContext":{"runAsNonRoot":true,"runAsUser":65534,"seccompProfile":{"type":"RuntimeDefault"}},"containers":[{"name":"dns-check","securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}}]}}' -- nslookup huggingface.co
kubectl wait --for=jsonpath='{.status.containerStatuses[0].state.terminated}' pod/dns-check --timeout=2m
kubectl logs dns-check
kubectl delete pod dns-check
```

**Fix:** if some of the host's DNS servers, from `resolvectl status`, don't answer, point K3s at one that does, in `dns`:

```bash
dns="<a DNS server that answers>"
echo "nameserver $dns" | sudo tee /etc/rancher/k3s/resolv.conf
echo "resolv-conf: /etc/rancher/k3s/resolv.conf" | sudo tee -a /etc/rancher/k3s/config.yaml
sudo systemctl restart k3s
kubectl -n kube-system rollout restart deploy/coredns
```

### The download Job fails with "SSL peer certificate or SSH remote key was not OK (CURL code: 60)"

The network re-signs HTTPS with a CA of its own, as a corporate TLS inspection such as Zscaler's or Netskope's does, with no proxy set. The host trusts that CA, so Helm and image pulls work, but the download and ROCm build Jobs trust only the public CAs in Lemonade's image, so their downloads from GitHub and Hugging Face fail. On a Mac, `l8s install` passes the CAs added to the System and login keychains, and `--dry-run` says how many; the network's may not be among them.

**Fix:** get the network's root certificate in PEM from whoever runs it, or from Keychain Access, then pass it, and run the install again:

```bash
security find-certificate -a -p -c "<the CA's name>" /Library/Keychains/System.keychain > network-ca.pem   # on a Mac
l8s install --trust-ca network-ca.pem
```

With Helm alone, set `trustedCAs` to the PEM, or `trustedCAsConfigMap` to a ConfigMap in the release's namespace that holds it under `ca.crt`.

### A computer on a VPN or Wi-Fi gets no replies from a host, SSH included

Its address falls in a pod, Service, or Docker network on the host, which routes the replies there, as `ip route` shows. **Fix:** move Docker's networks as [Keep Docker's networks off clients' addresses](several-hosts.md#keep-dockers-networks-off-clients-addresses) says.

### The port-forward fails

Another program holds port 13308. Forward another local port, and use it in the URL:

```bash
l8s forward --port 13309
```

For Open WebUI's `kubectl port-forward`, a lone `[::1]` line, or an error, means another program has port 8080: press Ctrl+C, run it again with `18080:80`, and open port 18080. Without the gateway, apps get "connection refused" once an upgrade or restart ends the port-forward with the old pod: start it again.

### Requests are slow, or get `engine_busy`

`l8s status` shows each engine's running and waiting requests, and its longest wait. Every slot running, with long waits, means the engine is full: add one for that label on a host with free GPU memory ([Size engines](models.md#size-engines)).

### A small model takes most of the GPU's memory

Lemonade sizes the context itself: on a Strix Halo, Qwen3-4B-Instruct-2507 took about 39 GiB, against under 4 GiB at 8,192 tokens.

**Fix:** set an engine's `ctxSize`, or every model's size in a values file, such as `ctx.yaml`:

```yaml
settings:
  ctx_size: 8192
```

```bash
l8s install --values ctx.yaml
```

### The pod restarts when it loads a model

If `l8s status` shows `last ended OOMKilled`, Lemonade sized the context past the pod's memory limit, or a containerized node's. `l8s logs --previous` shows the log up to the kill.

**Fix:** set a smaller one, as `ctx.yaml` above does.

### A model's engines stay unregistered, or every engine on a host stops serving

A model's file changed after its download. Before its engines register, they stay unregistered, with the reason `NotRegistered` in `kubectl -n lemonade get modeldeployments -o wide`. Changed while they serve, it takes every engine on that Lemonade out of rotation until the files match again. **Fix:** check the pin, or rerun `l8s install` with your install's flags, such as `--cpu`, to download it again.

### K3s stops after a restore

Without the archive's token, K3s stops with `bootstrap data already found and encrypted with different token`. Over a folder a server already ran from, it stops, naming files "newer than datastore". **Fix:** restore into an empty folder, with the token from the same archive, as [Back up and restore](lemonade-on-kubernetes.md#k3ss-datastore) does.

### Every upgrade and rollback fails after the Prometheus Operator's CRDs are removed

The chart's PodMonitor needs them. **Fix:** apply the PodMonitor CRD again, then upgrade with `metrics: {podMonitor: {enabled: false}}`.

### A model runs on the CPU, though the host has a GPU

With `backend=auto`, Lemonade picks the best llama.cpp build on the volume, and a lone CPU build stays in use. **Fix:** set the backend, and the pod's GPU if needed, in a values file such as `gpu.yaml`:

```yaml
backend: vulkan
devices:
  amd.com/gpu: 1
```

```bash
l8s install --values gpu.yaml
```

After an install with `--cpu`, run `l8s install` without it first, then set `backend: auto` and `devices: {amd.com/gpu: 1}`.

### After a reboot, a Lemonade pod shows `UnexpectedAdmissionError`

It started before AMD's device plugin offered the GPU again. A replacement pod runs. **Fix:** remove the failed one:

```bash
kubectl -n lemonade delete pod --field-selector=status.phase=Failed
```

### The GPU's memory stays taken after `sudo systemctl stop k3s`

Stopping K3s leaves its pods running, engines included. **Fix:** stop them, keeping the cluster's data:

```bash
sudo /usr/local/bin/k3s-killall.sh
```

### `kubectl` says K3s's certificate has expired

K3s's certificates last a year, and K3s renews them only when it starts within 120 days of their end. **Fix:** run `sudo systemctl restart k3s` in that window each year.

### The host's disk fills up

K3s evicts pods once its disk has less than 5% free. The models' volume, and with several hosts zot's, live under `/var/lib/rancher/k3s/storage`, their sizes unenforced; a model you remove leaves both at the upgrade after. K3s's audit log takes at most 2.2 GB over its default 14 days, and up to 0.15 GB more a day `l8s install --audit-days` adds. **Fix:** remove unneeded models from `models`, keeping one, since the volume keeps the last ones while none is declared, and upgrade twice.

## Questions

**How safe is it?** With the gateway, [security.md](../security.md) says what's protected, and what isn't. Without it, only the host reaches Lemonade, with no TLS and one shared key. That key can't change Lemonade's settings, but can load and delete models, read Lemonade's log and slots, and erase slots.
