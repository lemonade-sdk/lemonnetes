# Chat in the browser

Give people a chat page that calls your models through the gateway. AMD's [llm-chat](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/llm-chat) blueprint is Open WebUI with its own model server. On Lemonnetes, two chat apps call the gateway instead, and differ in whose key a chat runs with:

- **Open WebUI** is for one person, or a group that may share a key and its tags. It has one key for the install, in the namespace's Secret, and everyone signed in acts as its person, at its tags, so the gateway's audit logs every chat under that person. You reach it through a port-forward, or an HTTPS address of your own. It shows images in answers only from Open WebUI, by its own header. Idle after chats on kind, it used 722 MiB.
- **LibreChat** is for several people, each at their own tags. Each person enters their own key, which LibreChat keeps in MongoDB, encrypted, so the audit logs each chat under the person who sent it. You reach it at an HTTPS address, through an Envoy in its namespace. It shows images in answers only from LibreChat, by Envoy's header, so only through Envoy. Idle after chats on kind, its three pods used 632 MiB.

Checked with Open WebUI 0.13.5, from its chart 18.5.0, and LibreChat 0.8.9, from its chart 3.2.4, on kind, on the CPU.

## Open WebUI

Install it as [Connect apps](../connect-apps.md#open-webui) says; it needs nothing more. It sends the namespace's key for everyone signed in: on kind, the audit recorded alice's and bob's chats both under alice, the key's person. For bob's own tags, install a second Open WebUI with his key, in its own namespace.

## What LibreChat needs

- **Tools:** those [Set up a namespace](README.md#set-up-a-namespace) lists, and in bash, `openssl`.
- **A certificate** for the name people will use, such as `chat.example.com`, in `chat.crt` and `chat.key`. On kind, one for `localhost`.
- **A default model:** LibreChat refuses an empty list, so [values.yaml](../../../deploy/blueprints/chat/chart/values.yaml) names Qwen3-0.6B-GGUF. Name one of your install's models.

## Install it

1. Name the namespace, `chat`, as [kustomization.yaml](../../../deploy/blueprints/chat/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=chat
   ```

   ```powershell
   $ns = "chat"
   ```

2. LibreChat never reads the `l8s-key` Secret, so close bob's key and delete it, in either shell:

   ```bash
   kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
   kubectl -n "$ns" delete secret l8s-key
   ```

3. Download LibreChat's chart, check its SHA-256, and unpack it:

   ```bash
   mkdir -p deploy/blueprints/chat/chart/charts
   helm pull oci://ghcr.io/librechat-ai/librechat-chart/librechat --version 3.2.4 -d deploy/blueprints/chat/chart/charts
   (cd deploy/blueprints/chat/chart/charts && echo "3962f6e6caea1683ad2c66cfce230c2eb4a46986bbdd9dd3af8944ec1270e291  librechat-3.2.4.tgz" | sha256sum -c) &&
   tar -xzf deploy/blueprints/chat/chart/charts/librechat-3.2.4.tgz -C deploy/blueprints/chat/chart/charts
   ```

   ```powershell
   $charts = "deploy/blueprints/chat/chart/charts"
   New-Item -ItemType Directory -Force $charts | Out-Null
   helm pull oci://ghcr.io/librechat-ai/librechat-chart/librechat --version 3.2.4 -d $charts
   if ((Get-FileHash "$charts/librechat-3.2.4.tgz").Hash -ne "3962f6e6caea1683ad2c66cfce230c2eb4a46986bbdd9dd3af8944ec1270e291") { throw "librechat-3.2.4.tgz doesn't match its SHA-256" }
   tar -xzf "$charts/librechat-3.2.4.tgz" -C $charts
   ```

4. Make LibreChat's secrets, on standard input: the keys that encrypt people's keys and sign sign-ins, and MongoDB's password:

   ```bash
   pw=$(openssl rand -hex 24)
   kubectl -n "$ns" apply -f - <<EOF
   apiVersion: v1
   kind: Secret
   metadata:
     name: librechat-credentials-env
   stringData:
     CREDS_KEY: $(openssl rand -hex 32)
     CREDS_IV: $(openssl rand -hex 16)
     JWT_SECRET: $(openssl rand -hex 32)
     JWT_REFRESH_SECRET: $(openssl rand -hex 32)
     MONGO_PASSWORD: $pw
     MONGO_URI: mongodb://librechat:$pw@mongodb.chat.svc:27017/LibreChat?authSource=admin
   EOF
   ```

   ```powershell
   function New-Hex($bytes) { $b = [byte[]]::new($bytes); [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b); -join ($b | ForEach-Object { $_.ToString("x2") }) }
   $pw = New-Hex 24
   @"
   apiVersion: v1
   kind: Secret
   metadata:
     name: librechat-credentials-env
   stringData:
     CREDS_KEY: $(New-Hex 32)
     CREDS_IV: $(New-Hex 16)
     JWT_SECRET: $(New-Hex 32)
     JWT_REFRESH_SECRET: $(New-Hex 32)
     MONGO_PASSWORD: $pw
     MONGO_URI: mongodb://librechat:$pw@mongodb.chat.svc:27017/LibreChat?authSource=admin
   "@ | kubectl -n $ns apply -f -
   ```

   Then Envoy's certificate, in either shell:

   ```bash
   kubectl -n "$ns" create secret tls chat-tls --cert=chat.crt --key=chat.key
   ```

5. Install it, and wait for it, in either shell. Keep the `-n`, since LibreChat's chart names no namespace:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/chat -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status statefulset/mongodb --timeout=10m
   kubectl -n "$ns" rollout status deployment/librechat --timeout=15m
   kubectl -n "$ns" rollout status deployment/envoy --timeout=5m
   ```

## Add people

Sign-up is off, so make each account in LibreChat's pod, with a password of at least 8 characters. The first account is the admin: it lists people, but can't read their chats or set their passwords.

```bash
read -rsp "alice's first password: " password && echo
printf '%s\n' "$password" | kubectl -n "$ns" exec -i deploy/librechat -- node config/create-user.js alice@example.com Alice alice --email-verified=true
```

```powershell
$password = [Net.NetworkCredential]::new("", (Read-Host "alice's first password" -AsSecureString)).Password
$password | kubectl -n $ns exec -i deploy/librechat -- node config/create-user.js alice@example.com Alice alice --email-verified=true
```

It prints `User created successfully!`.

## Give each person their key

1. An operator issues alice a key at her tags, as [Give each person a key](../lemonade-on-kubernetes.md#give-each-person-a-key) says, and gives it to her privately:

   ```bash
   l8s key create --user alice --label finance --expires 30d --print
   ```

2. alice signs in, opens the model menu at the top left, points at **Lemonnetes**, and clicks its gear, **Set API Key**. She pastes the key, picks **in 30 days** for its expiration in place of the default 12 hours, and presses **Submit**.

**What you should see:** the model menu lists the models her key reaches, and the gateway's audit records her chats under alice, at `finance`, on that tag's engine.

When a key closes or expires, the next answer is an error ending in `401 send a key that is open and unexpired`. Issue a new key, entered the same way.

## Reach it

People reach LibreChat through Envoy's Service, a LoadBalancer on port 443 with `externalTrafficPolicy: Local`. Only the node running Envoy's pod answers, so point the certificate's name at it (`kubectl -n "$ns" get pod -l app.kubernetes.io/name=envoy -o wide`), and move the name if the pod moves. `Local` keeps each browser's address, which LibreChat's limit of 7 sign-ins in 5 minutes per address needs.

Without a LoadBalancer, as on kind, forward Envoy's port and open `https://localhost:8443`. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/envoy 8443:443 >/dev/null &
```

Through a port-forward, everyone shares one address, and so the 7 sign-ins. Never forward LibreChat's own port, which skips Envoy's policy.

To replace the certificate, replace the `chat-tls` Secret, and restart Envoy, in either shell:

```bash
kubectl -n "$ns" create secret tls chat-tls --cert=chat.crt --key=chat.key --dry-run=client -o yaml | kubectl -n "$ns" apply -f -
kubectl -n "$ns" rollout restart deployment/envoy
```

## Check it from the shell

With `email`, `password`, a person's `key`, and a `model` their key reaches set, this signs in, enters the key, and asks a question through Envoy, with no secret in an argument. Drop `--cacert chat.crt` for a certificate from a public CA. It prints `2`, the page's policies, then the answer. On Windows, the browser's steps above are the check:

```bash
url=https://localhost:8443
curl -sf --retry 30 --retry-delay 2 --retry-all-errors --cacert chat.crt -D - -o /dev/null "$url/" | grep -ci '^content-security-policy:'
ua='Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36'
token=$(email=$email password=$password jq -n '{email: env.email, password: env.password}' | curl -sf --cacert chat.crt -H 'Content-Type: application/json' -d @- "$url/api/auth/login" | jq -r .token)
key=$key jq -n '{name: "Lemonnetes", value: ({apiKey: env.key} | tojson), expiresAt: (now + 30 * 86400 | todate)}' | curl -sf --cacert chat.crt -X PUT -H @<(printf 'Authorization: Bearer %s\n' "$token") -H 'Content-Type: application/json' -d @- "$url/api/keys"
convo=$(jq -n --arg model "$model" '{text: "What is 7 times 6? Answer with the number only. /no_think", endpoint: "Lemonnetes", endpointType: "custom", $model, parentMessageId: "00000000-0000-0000-0000-000000000000"}' | curl -sf --cacert chat.crt -A "$ua" -H @<(printf 'Authorization: Bearer %s\n' "$token") -H 'Content-Type: application/json' -d @- "$url/api/agents/chat/Lemonnetes" | jq -r .conversationId)
for _ in $(seq 90); do
  answer=$(curl -sf --cacert chat.crt -A "$ua" -H @<(printf 'Authorization: Bearer %s\n' "$token") "$url/api/messages/$convo" | jq -r '[.[] | select(.isCreatedByUser | not) | .content[]?.text // empty] | join("")')
  [ -n "$answer" ] && break
  sleep 2
done
echo "$answer"
```

## How LibreChat is wired

[deploy/blueprints/chat](../../../deploy/blueprints/chat) installs three pods, each without root, under restricted Pod Security, with a read-only root file system and no Kubernetes token:

- **LibreChat,** from its chart, with the image pinned by digest. Its one endpoint, `Lemonnetes`, is the gateway. Agents, MCP servers, web and file search, the marketplace, and shared links are off, and its own Content Security Policy is on. Its liveness probe waits 5 minutes to start.
- **MongoDB 8.0,** in place of the chart's, whose Bitnami images are frozen: for accounts, chats, and keys, with a password, a 2 GiB volume, and a 256 MiB cache, in [mongodb.yaml](../../../deploy/blueprints/chat/mongodb.yaml).
- **Envoy,** the front door, from the docs fetcher's image: it serves HTTPS on port 443 with your certificate, and adds a second Content Security Policy to every response: `img-src 'self' data: blob:; media-src 'self' data: blob:`.
- **NetworkPolicies:** only Envoy takes connections from outside the namespace, on its HTTPS port.

**Why a second policy:** a model steered by a document or web page can write a Markdown image whose URL carries the chat, which the browser, unlimited by NetworkPolicies, fetches. LibreChat's own policy allows images from any HTTPS site, and browsers enforce every policy a page carries, so Envoy's narrows it. On kind, Chromium blocked such an image through Envoy, with reason `csp`, and fetched it through a port-forward to LibreChat.

What stays in the namespace:

- **The chats,** in MongoDB, as plain text, readable by anyone who reads its volume. MongoDB deletes each 720 hours after it starts.
- **The keys,** in MongoDB, encrypted with `CREDS_KEY`, from the `librechat-credentials-env` Secret. Anyone who reads both can use every person's key, so keep the namespace's Secrets to the people who run LibreChat.
- **Files:** pictures go to a 1 GiB volume, and other files to an emptyDir at `/app/uploads`, which a restart empties.

Good to know:

- **No internet, and no stray DNS lookups,** which NetworkPolicies can't stop. `NPM_CONFIG_UPDATE_NOTIFIER` stops LibreChat's npm update check, `/etc/mongosh.conf`, in [mongodb.yaml](../../../deploy/blueprints/chat/mongodb.yaml), stops mongosh's telemetry, update check, and snippet index, and the pods name each Service in full, as `<service>.<namespace>.svc`. On kind, from the install through a chat, no lookup left the cluster.
- **Memory under load:** on kind, on the CPU, with Qwen3-0.6B-GGUF engines, alice and bob each chatting in 10 tabs at once, sampled for 330 seconds:

  | Pod | Idle after chats, MiB | Most under load, MiB |
  | --- | --- | --- |
  | Open WebUI | 722 | 751 |
  | LibreChat | 403 | 594 |
  | MongoDB | 205 | 314 |
  | Envoy | 24 | 35 |

## Remove it

Delete the namespace, with LibreChat's volumes, accounts, chats, and stored keys:

```bash
kubectl delete namespace "$ns"
```

People's own keys stay open until they expire. Close each with `l8s key close`, by its ID from `l8s key list`.
