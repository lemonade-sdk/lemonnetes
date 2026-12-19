# Connect apps to the gateway

Every app needs four things. For an app in the cluster, `l8s connect` sets them up ([below](#apps-in-the-cluster)); for one elsewhere, `l8s env` prints all but the model name. [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) explains them:

- **The URL,** `OPENAI_BASE_URL`, at an address the gateway's certificate names. The chart's and cert-manager's certificates always name `localhost`, where `l8s forward` serves it. Yours must too. An app set up by Lemonade's own guides, ending in `/api/v1`, works as well: the gateway answers each of its `/v1` routes there too, but Anthropic's `/v1/messages`.
- **A key,** `OPENAI_API_KEY`. Everyone who uses the app acts as the key's person, at its tags.
- **A model name** from the install's [`models`](models.md#declare-models). An app's model list shows only those the key's tags may use.
- **The certificate,** at the path in `L8S_CA`. Outside the cluster, trust it for this URL only, never system-wide.

## Apps in the cluster

`l8s connect` sets up a namespace, making it if it's missing, for apps that call the gateway, in bash or PowerShell:

```bash
l8s connect demo-app --user alice --label finance
```

Each run sets:

- **Pod Security:** restricted. If someone else set another level, it stops and says so.
- **The certificate:** the `l8s-ca-bundle` ConfigMap holds `ca-certificates.crt`, the gateway's CA and Mozilla's public CAs, and `ca.crt`, the gateway's CA alone. The chart's admission policy mounts it at `/etc/l8s-ca-bundle` in every container of each new pod, and points `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, and `NODE_EXTRA_CA_CERTS` at `ca-certificates.crt` unless the container sets them. Python, requests, curl, and Node then verify the gateway and public sites. Restart pods that started before.
- **The network:** the `l8s-gateway` NetworkPolicy lets the namespace's pods reach only cluster DNS, the gateway, and each other. `--internet` adds HTTPS outside private addresses, for a public key only: it refuses `--label`, and a Secret holding a tagged key, before it changes anything, and names its key's ID in the policy's `l8s.lemonade-server.ai/internet-for-key` annotation. A run without `--internet` closes the policy before it writes a key. Connect tagged apps and apps that need the internet in separate namespaces. Policies add up, so add your own for anything else, but none that lets a tagged key's namespace reach the internet.
- **The key:** alice's, at `finance`, in the `l8s-key` Secret's `key`, never printed. A run keeps alice's live key at `finance` there, and replaces one this install issued that closed or expired; any other key stops it.

It prints the `env` for the app's containers: `OPENAI_BASE_URL`, at the gateway's name in the cluster, `L8S_MCP_URL`, and `OPENAI_API_KEY` from the Secret.

A key lasts at most `sessions.maxLifetimeDays`, 30 days by default, and the Secret's `l8s.lemonade-server.ai/expires-at` annotation says when it ends. Before then, replace it, and restart the app, which read the old key as it started:

```bash
l8s key rotate --secret demo-app/l8s-key
kubectl -n demo-app rollout restart deployment
```

`l8s key rotate` writes the same person a key at the same label into the Secret, then closes the old key, so pods still running with it get 401 until they restart. When the gateway's certificate changes, run `l8s connect` again, and restart the app.

## Open WebUI

[Open WebUI](https://github.com/open-webui/open-webui) is a chat app for the browser. Checked with Open WebUI 0.14.0, from its Helm chart 19.0.0, in the cluster. [deploy/open-webui/values.yaml](../../deploy/open-webui/values.yaml) pins its image by digest.

One install shares one key: its server sends the same key for everyone signed in to it, so the gateway can't tell them apart. They all act as the key's person, at its label, and the gateway's audit records every chat in the install under that one person. Install one Open WebUI per person, or per group that may share a key, each in its own namespace. A key per person needs direct connections from each browser, with CORS, which the gateway doesn't serve ([More routes](../../ROADMAP.md#the-gateway)).

Run these with `l8s`, `kubectl`, and Helm, in a clone of the repository at the release's tag, for its `deploy/open-webui/values.yaml`. [Run the demo](agents-with-coder.md#run-the-demo) makes one.

1. Connect a namespace for alice's Open WebUI, as [Apps in the cluster](#apps-in-the-cluster) says, in either shell:

   ```bash
   l8s connect open-webui --user alice
   ```

2. Install Open WebUI's chart, 19.0.0, from its registry by digest, so Helm takes no other bytes, in either shell. The first install downloads a 1.5 GB image:

   ```bash
   helm install open-webui oci://ghcr.io/open-webui/helm-charts/open-webui@sha256:1254d8f79b804c84a2c5bee68a7503e85394f6453ec52cdb81e3b422b0635cf5 --namespace open-webui -f deploy/open-webui/values.yaml
   kubectl -n open-webui rollout status statefulset/open-webui --timeout=15m
   ```

3. Forward its port, open `http://localhost:8080`, and create the first account, which administers Open WebUI and its key. Sign-up then closes, and the admin adds other people in **Admin Panel**, **Users**. A person the admin adds sees no model until the admin makes it public: in **Admin Panel**, **Settings**, **Models**, the model's edit button, then **Access**, and **Public** in place of **Private**. That saves at once and lasts across restarts. On Windows, run the port-forward in a second PowerShell window, without `>/dev/null &`:

   ```bash
   kubectl -n open-webui port-forward svc/open-webui 8080:80 >/dev/null &
   ```

[values.yaml](../../deploy/open-webui/values.yaml) sets:

- **The URL and the key:** `openaiBaseApiUrl` is the `lemonade` install's address in the cluster, as `l8s connect` prints it, and the key comes from the `l8s-key` Secret. With `ENABLE_PERSISTENT_CONFIG` off, Open WebUI rereads both at each start, so a change in **Admin Settings** lasts until a restart. After each answer, it also asks the model, with the key, for the chat's title, tags, and follow-up questions.
- **The certificate:** `AIOHTTP_CLIENT_SSL_CERT_FILE` names `ca.crt`, the gateway's CA alone, with verification on. Open WebUI's aiohttp connections, such as to models, sign-in providers, and webhooks, then trust only it. So do its MCP and other tool-server clients. Its other HTTP clients, such as the requests library some web loaders use, trust the bundle the policy names.
- **No outside calls:** `OFFLINE_MODE` turns off update checks and model downloads. `SCARF_NO_ANALYTICS`, `DO_NOT_TRACK`, and `ANONYMIZED_TELEMETRY` keep analytics and telemetry off, as the image already sets them, and `ENABLE_OTEL` keeps OpenTelemetry off. `OLLAMA_BASE_URL` stops the search for Ollama. On kind, through startup, sign-in, and a chat, the pod looked up only the gateway's name, and the browser loaded only from Open WebUI. Features that call outside services, such as web search, image generation, and outside sign-in, are off. The NetworkPolicy blocks them even if an admin turns them on.
- **No images or frames from elsewhere:** `CONTENT_SECURITY_POLICY` lets the browser load images, media, and frames only from Open WebUI. A model steered by a document or a tool can write a Markdown image whose URL carries the chat, and the browser, which no NetworkPolicy limits, would fetch it. Open WebUI has no setting to stop showing such images, so the header is the fix, and it works through a port-forward too. On kind, the browser fetched an answer's image from a listener in the cluster without the header. With it, Chromium, driven by Playwright, failed the image's request with reason `csp`, over HTTP and HTTPS, no request reached the listening server, and chats still streamed. Its `frame-src` also stops an HTML preview's `<meta http-equiv="refresh">`, which needs no script: in Chromium, against Open WebUI 0.14.0, a preview's refresh loaded a listener's URL into the frame without it, and with it the frame showed an error page and no request reached the listener. A page from another site that an answer embeds with an `<iframe>` doesn't load either.
- **No code:** `ENABLE_TOOLS` and `ENABLE_FUNCTIONS` off refuse Python tools and functions, which would run in the pod, and `ENABLE_CODE_EXECUTION` and `ENABLE_CODE_INTERPRETER` off stop running an answer's code. They don't cover the preview of an answer's HTML, so `IFRAME_CSP` gives each preview a policy with no script and nothing from elsewhere. In Chromium, driven by Playwright, a preview's script reached a listener by navigating its frame, even with `CONTENT_SECURITY_POLICY` set; with `IFRAME_CSP`, the script didn't run, nothing reached the listener, and the preview's HTML and inline styles still showed. MCP and OpenAPI tool servers, such as the gateway's [shared tools](shared-tools.md), stay on. `ENABLE_PIP_INSTALL_FRONTMATTER_REQUIREMENTS` off stops pip installing the packages a tool's or function's frontmatter names. `ENABLE_COMMUNITY_SHARING` off removes sharing chats to Open WebUI's community site.
- **Accounts and chats:** `ENABLE_SIGNUP` off closes sign-up once the first account exists. `ENABLE_ADMIN_CHAT_ACCESS` and `ENABLE_ADMIN_EXPORT` off stop the admin reading or exporting other people's chats in Open WebUI. `ENABLE_MEMORIES` off keeps what a person says in one chat out of their others. **Stated risk:** an Open WebUI admin can reset a person's password and read their chats; the person notices because their password stops working. Anyone who can read the volume reads every chat.
- **The network:** beside `l8s connect`'s NetworkPolicy, one that lets nothing reach the pod. A port-forward bypasses it.
- **The pod:** no root, a read-only root filesystem with an empty `/tmp`, a 2 GiB volume for its accounts and chats, and 768 MiB of memory requested, up to 1.5 GiB. On kind, it used 701 to 950 MiB idle, and at most 1,177 MiB while its own model embedded a 1.1 MB document for retrieval, page cache included, with no OOM kill under the limit.

To serve Open WebUI to others, give it its own HTTPS address, such as through its chart's `ingress` values. Add an `ingress` rule to the NetworkPolicy for your ingress controller's pods on port 8080. Make the first account before anyone else can reach it.

To replace its key, or after the gateway's certificate changes, follow [Apps in the cluster](#apps-in-the-cluster), and restart with `kubectl -n open-webui rollout restart statefulset/open-webui`.

To remove Open WebUI with its volume, accounts, and chats, close its key with `l8s key close`, giving it the key from `kubectl -n open-webui get secret l8s-key -o go-template='{{.data.key | base64decode}}'` on standard input. Then run `helm -n open-webui uninstall open-webui` and `kubectl delete namespace open-webui`.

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
