# Connect apps to the gateway

Every app needs four things, and `l8s env` prints all but the model name. [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) explains them:

- **The URL,** `OPENAI_BASE_URL`, at an address the gateway's certificate names. The chart's and cert-manager's certificates always name `localhost`, where `l8s forward` serves it. Yours must too.
- **A key,** `OPENAI_API_KEY`. Everyone who uses the app acts as the key's person, at its tags.
- **A model name** from the install's [`models`](models.md#declare-models). An app's model list shows only those the key's tags may use.
- **The certificate,** at the path in `L8S_CA`. Trust it for this URL only, never system-wide.

## Open WebUI

[Open WebUI](https://github.com/open-webui/open-webui) is a chat app for the browser. Checked with Open WebUI 0.13.5, from its Helm chart 18.5.0, in the cluster. [deploy/open-webui/values.yaml](../../deploy/open-webui/values.yaml) pins its image by digest.

Its server sends one key for all its users, so install one Open WebUI per person, or per group that may share a key, each in its own namespace. A key per person needs direct connections from each browser, with CORS, which the gateway doesn't serve ([More routes](../../ROADMAP.md#the-gateway)).

Run these with `kubectl` and Helm, in a clone of the repository at the release's tag, for its `deploy/open-webui/values.yaml`. [Run the demo](agents-with-coder.md#run-the-demo) makes one.

1. Make a namespace for alice's Open WebUI, with the gateway's certificate and a key that goes straight into a Secret:

   ```bash
   export L8S_KEY=$(l8s key create --user alice --expires 30d)
   eval "$(l8s env)"
   kubectl create namespace open-webui
   kubectl label namespace open-webui pod-security.kubernetes.io/enforce=restricted
   kubectl -n open-webui create configmap l8s-ca --from-file=ca.crt="$L8S_CA"
   printf '%s' "$L8S_KEY" | kubectl -n open-webui create secret generic l8s-key --from-file=key=/dev/stdin
   ```

   ```powershell
   $env:L8S_KEY = l8s key create --user alice --expires 30d
   l8s env | Invoke-Expression
   kubectl create namespace open-webui
   kubectl label namespace open-webui pod-security.kubernetes.io/enforce=restricted
   kubectl -n open-webui create configmap l8s-ca --from-file=ca.crt="$env:L8S_CA"
   @{apiVersion = "v1"; kind = "Secret"; metadata = @{name = "l8s-key"}; stringData = @{key = $env:L8S_KEY}} | ConvertTo-Json | kubectl -n open-webui create -f -
   ```

2. Download Open WebUI's chart, and check its SHA-256. bash prints `open-webui-18.5.0.tgz: OK`:

   ```bash
   curl -fsSL -o open-webui-18.5.0.tgz https://helm.openwebui.com/open-webui-18.5.0.tgz
   echo "20f797d3daa89081aa96a8aea7bdf893029d6ec121e5b0af9d6c33a0e3385d53  open-webui-18.5.0.tgz" | sha256sum -c
   ```

   ```powershell
   curl.exe -fsSL -o open-webui-18.5.0.tgz https://helm.openwebui.com/open-webui-18.5.0.tgz
   if ((Get-FileHash open-webui-18.5.0.tgz).Hash -ne "20f797d3daa89081aa96a8aea7bdf893029d6ec121e5b0af9d6c33a0e3385d53") { throw "open-webui-18.5.0.tgz doesn't match its SHA-256" }
   ```

   If the check passes, install it in either shell. The first install downloads a 1.6 GB image:

   ```bash
   helm install open-webui open-webui-18.5.0.tgz --namespace open-webui -f deploy/open-webui/values.yaml
   kubectl -n open-webui rollout status statefulset/open-webui --timeout=15m
   ```

3. Forward its port, open `http://localhost:8080`, and create the first account, which administers Open WebUI and its key. On Windows, run the port-forward in a second PowerShell window, without `>/dev/null &`:

   ```bash
   kubectl -n open-webui port-forward svc/open-webui 8080:80 >/dev/null &
   ```

[values.yaml](../../deploy/open-webui/values.yaml) sets:

- **The URL and the key:** `openaiBaseApiUrl` is the gateway's address in the cluster, and the key comes from the `l8s-key` Secret. With `ENABLE_PERSISTENT_CONFIG` off, Open WebUI rereads both at each start, so a change in **Admin Settings** lasts until a restart. After each answer, it also asks the model, with the key, for the chat's title, tags, and follow-up questions.
- **The certificate:** `AIOHTTP_CLIENT_SSL_CERT_FILE` names the CA file, with verification on. Open WebUI's aiohttp connections, such as to models, sign-in providers, and webhooks, then trust that file in place of the public CAs. So do its MCP and other tool-server clients. Its other HTTP clients keep the public CAs, such as the requests library some web loaders use. Without the setting, the model menu is empty, and `kubectl -n open-webui logs statefulset/open-webui` shows `CERTIFICATE_VERIFY_FAILED`.
- **No outside calls:** `OFFLINE_MODE` turns off update checks and model downloads. The image turns off telemetry, and `OLLAMA_BASE_URL` stops the search for Ollama. On kind, through startup, sign-in, and a chat, the pod looked up only the gateway's name, and the browser loaded only from Open WebUI. Features that call outside services, such as web search, image generation, and outside sign-in, are off. The NetworkPolicy blocks them even if an admin turns them on.
- **The network:** a NetworkPolicy lets the pod reach only cluster DNS and the gateway, and lets nothing reach the pod. A port-forward bypasses it. It names the gateway's namespace and release, `lemonade`: change them for another install.
- **The pod:** restricted Pod Security, no root, and a 2 GiB volume for its accounts and chats.

To serve Open WebUI to others, give it its own HTTPS address, such as through its chart's `ingress` values. Add an `ingress` rule to the NetworkPolicy for your ingress controller's pods on port 8080. Make the first account before anyone else can reach it.

A key lasts at most `sessions.maxLifetimeDays`, 30 days by default. To replace it, close the old key, in bash or PowerShell:

```bash
kubectl -n open-webui get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
```

Then issue a new key into the Secret, and restart:

```bash
kubectl -n open-webui delete secret l8s-key
export L8S_KEY=$(l8s key create --user alice --expires 30d)
printf '%s' "$L8S_KEY" | kubectl -n open-webui create secret generic l8s-key --from-file=key=/dev/stdin
kubectl -n open-webui rollout restart statefulset/open-webui
```

```powershell
kubectl -n open-webui delete secret l8s-key
$env:L8S_KEY = l8s key create --user alice --expires 30d
@{apiVersion = "v1"; kind = "Secret"; metadata = @{name = "l8s-key"}; stringData = @{key = $env:L8S_KEY}} | ConvertTo-Json | kubectl -n open-webui create -f -
kubectl -n open-webui rollout restart statefulset/open-webui
```

When the gateway's certificate changes, rerun step 1's `l8s env` line. Then replace the ConfigMap, and restart Open WebUI:

```bash
kubectl -n open-webui delete configmap l8s-ca
kubectl -n open-webui create configmap l8s-ca --from-file=ca.crt="$L8S_CA"
kubectl -n open-webui rollout restart statefulset/open-webui
```

```powershell
kubectl -n open-webui delete configmap l8s-ca
kubectl -n open-webui create configmap l8s-ca --from-file=ca.crt="$env:L8S_CA"
kubectl -n open-webui rollout restart statefulset/open-webui
```

To remove Open WebUI with its volume, accounts, and chats, close its key as above. Then run `helm -n open-webui uninstall open-webui` and `kubectl delete namespace open-webui`.

## Continue

[Continue](https://github.com/continuedev/continue) is a coding assistant for VS Code and JetBrains. Checked with Continue 2.1.0 in OpenVSCode Server 1.105.1, through `l8s forward`.

Add the model to `~/.continue/config.yaml`, or `%USERPROFILE%\.continue\config.yaml` on Windows. Use `OPENAI_BASE_URL` as `apiBase`, `OPENAI_API_KEY` as `apiKey`, and the full path in `L8S_CA` as `caBundlePath`. A new file looks like this:

```yaml
name: Lemonnetes
version: 1.0.0
schema: v1
models:
  - name: Qwen3-4B-Instruct-2507-GGUF
    provider: openai
    model: Qwen3-4B-Instruct-2507-GGUF
    apiBase: https://localhost:13308/v1
    apiKey: <the key>
    roles: [chat, edit, apply]
    requestOptions:
      caBundlePath: /home/alice/.config/l8s/ca-lemonade-lemonade.pem
```

The file holds the key, so keep it private. `caBundlePath` trusts the certificate, beside the public CAs, for this model's requests only. Without it, the chat fails with "Connection error.".

Chat, edit, and apply work through `/v1/chat/completions`. Autocomplete needs `/v1/completions`, which the gateway doesn't serve ([More routes](../../ROADMAP.md#the-gateway)). Codebase indexing, through the gateway's embeddings, is untested.

## n8n

[n8n](https://github.com/n8n-io/n8n) runs workflows whose AI nodes call an OpenAI-compatible API. Checked with n8n 2.49.9's container image, on Linux. You need Docker on Linux: on Windows, a container on the host's network can't reach `l8s forward`.

1. Save as `n8n.env`. It names the certificate, serves only `http://localhost:5678`, and turns off usage data and update checks:

   ```ini
   NODE_EXTRA_CA_CERTS=/l8s-ca.pem
   N8N_LISTEN_ADDRESS=127.0.0.1
   N8N_DIAGNOSTICS_ENABLED=false
   N8N_VERSION_NOTIFICATIONS_ENABLED=false
   ```

2. With the key in `L8S_KEY`, start n8n on the host's network, with the certificate mounted read-only. n8n reaches the gateway at the host's address, or at `localhost` through `l8s forward`:

   ```bash
   eval "$(l8s env)"
   image=docker.n8n.io/n8nio/n8n:2.49.9@sha256:ad0b4e4601b7bdc1bcf21aa19532001536e6db37410854a5bd8558351f08eeea
   docker run -d --name n8n --network host --env-file n8n.env -v n8n_data:/home/node/.n8n -v "$L8S_CA:/l8s-ca.pem:ro" "$image"
   ```

3. Open n8n, make its owner account, and add an **OpenAI** credential, with `OPENAI_API_KEY` as its **API Key** and `OPENAI_BASE_URL` as its **Base URL**.
4. Make a workflow of a **When chat message received** trigger and a **Basic LLM Chain**, whose model is an **OpenAI Chat Model** with that credential and `Qwen3-4B-Instruct-2507-GGUF` from its list. **Open chat** sends it a message.

`NODE_EXTRA_CA_CERTS` adds the certificate to Node's public CAs, for every connection n8n makes. The chart's certificate vouches for the gateway alone. With cert-manager, it's a CA that may vouch only for the gateway's names and addresses. Without it, the chat answers "Error in workflow", and the model node shows "unable to verify the first certificate".

The OpenAI Chat Model calls `/v1/responses`, or `/v1/chat/completions` with **Use Responses API** off. Both work.
