# Connect apps to the gateway

Point an OpenAI-compatible app at the gateway, in the cluster or outside it. The gateway serves chat completions, Responses, Anthropic's Messages, embeddings, reranking, transcription, speech, and image generation, but not `/v1/completions` or image edits ([every route](models.md#what-lemonade-features-work-and-how-to-set-them)). Every app needs four things. For an app in the cluster, `l8s connect` sets them up ([below](#apps-in-the-cluster)); for one elsewhere, `l8s env` prints all but the model name. [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) explains them:

- **The URL,** `OPENAI_BASE_URL`, at an address the gateway's certificate names. The chart's and cert-manager's certificates always name `localhost`, where `l8s forward` serves it; yours must too. A URL from Lemonade's own guides, ending in `/api/v1`, works as well: the gateway answers each of its `/v1` routes there too, except Anthropic's `/v1/messages`.
- **A key,** `OPENAI_API_KEY`. Everyone who uses the app acts as the key's person, at its tags.
- **A model name** from the install's [`models`](models.md#declare-models). An app's model list shows only those the key's tags may use.
- **The certificate,** at the path in `L8S_CA`. Outside the cluster, trust it for this URL only, never system-wide.

## Apps in the cluster

`l8s connect` sets up a namespace for apps that call the gateway, making it if it's missing. Run it in bash or PowerShell:

```bash
l8s connect demo-app --user alice --label finance
```

Each run sets:

- **Pod Security:** restricted. If someone else set another level, it stops and says so.
- **The certificate:** the `l8s-ca-bundle` ConfigMap holds `ca-certificates.crt`, the gateway's CA and Mozilla's public CAs, and `ca.crt`, the gateway's CA alone. The chart's admission policy mounts it at `/etc/l8s-ca-bundle` in each new pod, and points `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, and `NODE_EXTRA_CA_CERTS` at `ca-certificates.crt` unless the container sets them. Restart pods that started before.
- **The network:** the `l8s-gateway` NetworkPolicy lets the namespace's pods reach only cluster DNS, the gateway, and each other. `--internet` adds HTTPS outside private addresses, for a public key only: it refuses `--label`, and a Secret holding a tagged key. Connect tagged apps and apps that need the internet in separate namespaces. Policies add up, so add your own for anything else, but none that lets a tagged key's namespace reach the internet.
- **The key:** alice's, at `finance`, in the `l8s-key` Secret's `key`, never printed. A later run keeps it while it's live, and replaces it once closed or expired; any other key there stops it.

It prints the `env` for the app's containers: `OPENAI_BASE_URL`, at the gateway's name in the cluster, `L8S_MCP_URL`, and `OPENAI_API_KEY` from the Secret.

A key lasts at most `sessions.maxLifetimeDays`, 30 days by default, as the Secret's `l8s.lemonade-server.ai/expires-at` annotation shows. Before then, replace it, and restart the app:

```bash
l8s key rotate --secret demo-app/l8s-key
kubectl -n demo-app rollout restart deployment
```

`l8s key rotate` writes a new key for the same person and label into the Secret, then closes the old one, so running pods get 401 until they restart. When the gateway's certificate changes, run `l8s connect` again, and restart the app.

## Open WebUI

[Open WebUI](https://github.com/open-webui/open-webui) is a chat app for the browser. You'll install it in the cluster, with a key of alice's. Checked with Open WebUI 0.14.0, from its Helm chart 19.0.0; [deploy/open-webui/values.yaml](../../deploy/open-webui/values.yaml) pins its image by digest.

> [!WARNING]
> One install shares one key: everyone signed in acts as the key's person, at its label, and the gateway's audit records every chat under that person. Install one Open WebUI per person, or per group that may share a key, each in its own namespace.

You need `l8s`, `kubectl`, and Helm, in a clone of the repository at the release's tag, for its `deploy/open-webui/values.yaml`. [Run the demo](agents-with-coder.md#run-the-demo) makes one.

1. Connect a namespace for alice's Open WebUI, as [Apps in the cluster](#apps-in-the-cluster) says, in either shell:

   ```bash
   l8s connect open-webui --user alice
   ```

2. Install Open WebUI's chart, 19.0.0, from its registry by digest, so Helm takes no other bytes, in either shell. The first install downloads a 1.5 GB image:

   ```bash
   helm install open-webui oci://ghcr.io/open-webui/helm-charts/open-webui@sha256:1254d8f79b804c84a2c5bee68a7503e85394f6453ec52cdb81e3b422b0635cf5 --namespace open-webui -f deploy/open-webui/values.yaml
   kubectl -n open-webui rollout status statefulset/open-webui --timeout=15m
   ```

3. Forward its port, open `http://localhost:8080`, and create the first account, which administers Open WebUI and its key. On Windows, run the port-forward in a second PowerShell window, without `>/dev/null &`:

   ```bash
   kubectl -n open-webui port-forward svc/open-webui 8080:80 >/dev/null &
   ```

   Sign-up then closes, and the admin adds other people in **Admin Panel**, **Users**. They see no model until the admin makes it public: in **Admin Panel**, **Settings**, **Models**, the model's edit button, then **Access**, choose **Public**.

### What its values set

[values.yaml](../../deploy/open-webui/values.yaml) holds each setting.

- **The URL and the key:** `openaiBaseApiUrl` is the gateway's address in the cluster, and the key comes from the `l8s-key` Secret. With `ENABLE_PERSISTENT_CONFIG` off, Open WebUI rereads both at each start, so a change in **Admin Settings** lasts until a restart. After each answer, it also asks the model for the chat's title, tags, and follow-up questions.
- **The certificate:** `AIOHTTP_CLIENT_SSL_CERT_FILE` names `ca.crt`, the gateway's CA alone, so Open WebUI's connections to models and its MCP and tool-server clients trust only it. Its other HTTP clients trust the bundle the policy names.
- **No outside calls:** update checks, model downloads, analytics, telemetry, and features that call outside services, such as web search and outside sign-in, are off, and the NetworkPolicy blocks them even if an admin turns them on.
- **No images or frames from elsewhere:** a model steered by a document or a tool can write a Markdown image whose URL carries the chat, and the browser would fetch it. So `CONTENT_SECURITY_POLICY` lets the browser load images, media, and frames only from Open WebUI, and `IFRAME_CSP` gives each preview of an answer's HTML no script and nothing from elsewhere. Tested in Chromium, both stopped the leaks they target, and chats still streamed.
- **No code:** Python tools and functions, running an answer's code, and sharing chats to Open WebUI's community site are off. MCP and OpenAPI tool servers, such as the gateway's [shared tools](shared-tools.md), stay on.
- **Accounts and chats:** sign-up closes once the first account exists. The admin can't read or export other people's chats in Open WebUI, and memories are off. **Stated risk:** an Open WebUI admin can reset a person's password and read their chats; the person notices because their password stops working. Anyone who can read the volume reads every chat.
- **The network and pod:** a NetworkPolicy lets nothing reach the pod, though a port-forward bypasses it. The pod runs without root, on a read-only root filesystem, with a 2 GiB volume for its accounts and chats, and 768 MiB of memory requested, up to 1.5 GiB. On kind, it used 701 to 950 MiB idle, and at most 1,177 MiB while its own model embedded a 1.1 MB document for retrieval, page cache included, with no OOM kill under the limit.

### Share, rekey, or remove it

- **To serve it to others,** give it its own HTTPS address, such as through its chart's `ingress` values. Add an `ingress` rule to the NetworkPolicy for your ingress controller's pods on port 8080. Make the first account before anyone else can reach it.
- **To replace its key,** or after the gateway's certificate changes, follow [Apps in the cluster](#apps-in-the-cluster), and restart with `kubectl -n open-webui rollout restart statefulset/open-webui`.
- **To remove it** with its volume, accounts, and chats, close its key with `l8s key close`, giving it the key from `kubectl -n open-webui get secret l8s-key -o go-template='{{.data.key | base64decode}}'` on standard input. Then run `helm -n open-webui uninstall open-webui` and `kubectl delete namespace open-webui`.

## Continue

[Continue](https://github.com/continuedev/continue) is a coding assistant for VS Code and JetBrains. Checked with Continue 2.1.0 in OpenVSCode Server 1.105.1, through `l8s forward`.

Add the model to `~/.continue/config.yaml`, or `%USERPROFILE%\.continue\config.yaml` on Windows, with `OPENAI_BASE_URL` as `apiBase`, `OPENAI_API_KEY` as `apiKey`, and the full path in `L8S_CA` as `caBundlePath`. A new file looks like this:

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

The file holds the key, so keep it private. `caBundlePath` trusts the certificate for this model's requests only; without it, the chat fails with "Connection error.".

Chat, edit, and apply work, through `/v1/chat/completions`. Autocomplete needs `/v1/completions`, which the gateway doesn't serve ([More routes](../../ROADMAP.md#the-gateway)). Codebase indexing, through the gateway's embeddings, is untested.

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

`NODE_EXTRA_CA_CERTS` adds the certificate to Node's public CAs, for every connection n8n makes. Without it, the chat answers "Error in workflow", and the model node shows "unable to verify the first certificate".

The OpenAI Chat Model calls `/v1/responses`, or `/v1/chat/completions` with **Use Responses API** off. Both work.
