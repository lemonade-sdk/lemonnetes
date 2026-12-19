# Chat in the browser

AMD's [llm-chat](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/llm-chat) blueprint is Open WebUI, a chat app for the browser, with a model server of its own. On Lemonnetes, two chat apps call the gateway instead. They differ in whose key a chat runs with:

| | Open WebUI | LibreChat |
| --- | --- | --- |
| For | One person, or a group that may share a key and its tags | Several people, each at their own tags |
| Keys | One for the install, in the namespace's Secret. Everyone signed in acts as its person, at its tags | Each person enters their own in LibreChat, which keeps it in MongoDB, encrypted |
| The gateway's audit | Every chat under the key's person | Each chat under the person who sent it |
| Reached through | A port-forward, or an HTTPS address of your own | An HTTPS address, through an Envoy in its namespace |
| Images in answers | Only from Open WebUI, by its own header, through a port-forward too | Only from LibreChat, by Envoy's header. Through a port-forward to LibreChat itself, from any HTTPS site |
| Pods | 1 | 3: LibreChat, MongoDB, and Envoy |
| Memory on kind, idle after chats | 722 MiB | 632 MiB for the three |

Checked with Open WebUI 0.13.5, from its chart 18.5.0, and LibreChat 0.8.9, from its chart 3.2.4, on kind, on the CPU.

## Open WebUI

Install it as [Open WebUI](../connect-apps.md#open-webui) in Connect apps says. It needs nothing more.

Choose it when everyone who uses it may share one key: its server sends the namespace's key for everyone signed in. On kind, alice made the first account, added bob, and made the model public, as Connect apps says, and each asked a question. The gateway's audit recorded both chats, 8 requests with the titles, tags, and follow-up questions Open WebUI asks for, under alice, at her key's empty label. For bob's own tags, install a second Open WebUI with his key, in its own namespace.

## LibreChat

[LibreChat](https://github.com/LibreChat-AI/LibreChat) keeps each person's key, so their chats run at their own tags. [deploy/blueprints/chat](../../../deploy/blueprints/chat) installs:

- **LibreChat,** from its chart, with the image pinned by digest. Its one endpoint, `Lemonnetes`, is the gateway, and each person enters their own key for it. Agents, MCP servers, web and file search, the marketplace, and shared links are off. Each new chat expires 720 hours after it starts, and MongoDB then deletes it: in a trial on kind, a chat whose expiry was moved into the past was gone within 3 minutes 20 seconds. Its own Content Security Policy is on. It gets 5 minutes to start before its liveness probe counts: the chart's probe starts at once, and on kind it restarted LibreChat, which took 45 seconds to start beside a new MongoDB.
- **MongoDB 8.0,** for accounts, chats, and keys, with a password, and a 2 GiB volume. The chart's own MongoDB uses Bitnami's images, frozen since 2025-08-28, so this one is separate.
- **Envoy,** the front door: it serves HTTPS on port 443 with your certificate, and adds a second Content Security Policy to every response: `img-src 'self' data: blob:; media-src 'self' data: blob:`. Browsers enforce every policy a page carries. It uses the same Envoy image as the chart's docs fetcher.
- **NetworkPolicies:** only Envoy takes connections from outside the namespace, on its HTTPS port.

All three run without root, under restricted Pod Security, with a read-only root file system, and no Kubernetes token.

## Why a second policy

A model steered by a document or a web page can write a Markdown image whose URL carries the chat, and the browser, which no NetworkPolicy limits, fetches it. LibreChat's own policy allows images from any HTTPS site, and its settings only add sources. On kind, Chromium, driven by Playwright, opened a chat whose stored answer was a Markdown image on a listener's HTTPS port:

- **Through Envoy:** Chromium failed the image's request with reason `csp`, and no request reached the listener.
- **Through a port-forward to LibreChat's own Service:** the listener logged the request.

K3s ships Traefik, but `l8s install` turns it off. Traefik's header settings also replace a response's policy instead of adding one, which would drop LibreChat's own.

## Install it

These install LibreChat. You need `kubectl`, Helm, `jq`, and the `l8s` CLI, and in bash, `openssl`. Run them in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, `chat`, which [kustomization.yaml](../../../deploy/blueprints/chat/kustomization.yaml) names too. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell:

   ```bash
   ns=chat
   ```

   ```powershell
   $ns = "chat"
   ```

2. `l8s connect` wrote bob's key into the `l8s-key` Secret, which LibreChat never reads. Close it, and delete the Secret. The same lines run in either shell:

   ```bash
   kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
   kubectl -n "$ns" delete secret l8s-key
   ```

3. Download LibreChat's chart, check its SHA-256, and unpack it. bash prints `librechat-3.2.4.tgz: OK`:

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

4. Make LibreChat's secrets: the keys it encrypts people's keys and signs sign-ins with, and MongoDB's password. They go to `kubectl` on standard input, never as arguments:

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

   Then Envoy's certificate, for the name people will use, such as `chat.example.com`, from the files `chat.crt` and `chat.key`. The same line runs in either shell:

   ```bash
   kubectl -n "$ns" create secret tls chat-tls --cert=chat.crt --key=chat.key
   ```

5. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/chat -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status statefulset/mongodb --timeout=10m
   kubectl -n "$ns" rollout status deployment/librechat --timeout=15m
   kubectl -n "$ns" rollout status deployment/envoy --timeout=5m
   ```

   `-n` matters: `kubectl kustomize` 1.37 leaves LibreChat's objects without a namespace, since its chart names none.

   [values.yaml](../../../deploy/blueprints/chat/chart/values.yaml) names Qwen3-0.6B-GGUF as the endpoint's default model, since LibreChat refuses an empty list and stops. Name one of your install's models. Each person's model list comes from the gateway, with their key.

## Add people

LibreChat's sign-up is off. Make each account in its pod, with the password on standard input. The first account administers LibreChat: it lists people, but can't read their chats, and LibreChat 0.8.9 has no way for it to set their passwords, as a trial on kind checked. A password needs at least 8 characters:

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
   l8s key create --user alice --label finance --expires 30d
   ```

2. alice signs in to LibreChat, opens the model menu at the top left, points at **Lemonnetes**, and clicks its gear, **Set API Key**. She pastes the key, picks **in 30 days** under the key's expiration, in place of the default, 12 hours, and presses **Submit**.

Her chats then run at `finance`, and the model menu lists the models her key reaches. On kind, alice at `finance` and bob at `legal` each entered their key this way and asked a question. The gateway's audit recorded alice's chat and its title under alice, at `finance`, on the `finance` engine, and bob's under bob, at `legal`, on the `legal` engine.

When a key closes or expires, the person's next answer is an error that ends with `401 send a key that is open and unexpired`. Issue a new key, which they enter the same way.

## Reach it

Envoy's Service is a LoadBalancer on port 443, with `externalTrafficPolicy: Local`, so only the node that runs Envoy's pod answers on it. Give the certificate's name to that node's address, which `kubectl -n "$ns" get pod -l app.kubernetes.io/name=envoy -o wide` shows, and move the name with the pod if Kubernetes moves it to another node. LibreChat allows 7 sign-ins in 5 minutes from one address, so it needs each person's own. Envoy passes it on, and `externalTrafficPolicy: Local` keeps it: on kind, through the Service's node port, LibreChat logged the browser's address.

Without a LoadBalancer, as on kind, forward Envoy's port, and open `https://localhost:8443`, with a certificate for `localhost`. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/envoy 8443:443 >/dev/null &
```

Envoy adds its policy there too. But to LibreChat, everyone through a port-forward is one address, so 7 sign-ins in 5 minutes is everyone's: on kind, the eighth got `Too many login attempts, please try again after 5 minutes.` Never forward LibreChat's own port: its answers then carry only its own policy.

To replace the certificate, replace the `chat-tls` Secret, and restart Envoy, which reads it as it starts. The same lines run in either shell:

```bash
kubectl -n "$ns" create secret tls chat-tls --cert=chat.crt --key=chat.key --dry-run=client -o yaml | kubectl -n "$ns" apply -f -
kubectl -n "$ns" rollout restart deployment/envoy
```

## Check it from the shell

With `email`, `password`, a person's `key`, and `model`, one of the models their key reaches, set, these sign in, enter the key, and ask a question, through Envoy. The secrets go to `jq` in its environment and to `curl` as a header file, never as arguments, which other users on the host can read. LibreChat's API answers only browsers, so `curl` names one. `--cacert chat.crt` trusts a self-signed certificate; drop it for one from a public CA. bash prints `2`, the policies on the page, then the answer. On Windows, the browser's steps above are the check:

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

## What stays outside Lemonnetes

- **The chats:** in MongoDB, as plain text, until they expire. Anyone who reads MongoDB's volume reads every chat.
- **The keys:** in MongoDB, encrypted with `CREDS_KEY`, from the `librechat-credentials-env` Secret. Anyone who reads both can use every person's key until it expires. Keep the namespace's Secrets to the people who run LibreChat.
- **Files:** pictures go to a 1 GiB volume, and other files to an emptyDir at `/app/uploads`, which a restart empties.
- **The internet:** none. `l8s connect`'s NetworkPolicy lets the pods reach only DNS, the gateway, and each other, and `NPM_CONFIG_UPDATE_NOTIFIER` stops the check for npm's updates that LibreChat's image makes as it starts. `/etc/mongosh.conf`, in [mongodb.yaml](../../../deploy/blueprints/chat/mongodb.yaml), turns off telemetry, the update check, and the snippet index of mongosh, which MongoDB's image runs at first start. On kind, from the install through alice's and bob's chats, MongoDB's pod made no DNS lookups; without that file, its first start looked up `compass.mongodb.com`, the snippet index's host, 12 times. A NetworkPolicy can't stop those lookups, since policies add up, and `l8s connect`'s allows DNS. From a pod in another namespace, LibreChat's and MongoDB's ports didn't answer, and Envoy's did.
- **Names in DNS:** the pods name each Service as `<service>.<namespace>.svc`, Envoy asks for A and AAAA records at once, and MongoDB's name resolves before it's ready. On kind, from the install through a chat, no lookup left the cluster. With short names, Envoy's default of AAAA first, and MongoDB's name missing until it was ready, Envoy sent 360 lookups of its Service's name past the cluster to the host's DNS server in 5 minutes, under the host's search domains and as a name of its own, and LibreChat 48 of MongoDB's as it started.

## Measured

On kind, on the CPU, with 3 engines of Qwen3-0.6B-GGUF, for the empty label, `finance`, and `legal`. Each pod's memory is its cgroup's, sampled every second. Under load, alice and bob each sent "Write a five-sentence story about a lemon tree." in 10 browser tabs at once, sampled for 330 seconds.

| Pod | Idle after chats, MiB | Most under load, MiB |
| --- | --- | --- |
| Open WebUI | 722 | 751 |
| LibreChat | 403 | 594 |
| MongoDB | 205 | 314 |
| Envoy | 24 | 35 |

- **Open WebUI** sent all 40 requests, the chats and their titles, tags, and follow-ups, as alice, to the one engine at her key's empty label. That engine ran 4 at once, and refused 4 when its queue was full.
- **LibreChat** sent alice's to the `finance` engine and bob's to `legal`. 8 of its 20 answers were stored by the run's end, 300 seconds on, with the CPU shared by all 3 engines, and LibreChat stopped its title requests that waited too long.
- **MongoDB's cache** is capped at 256 MiB in [mongodb.yaml](../../../deploy/blueprints/chat/mongodb.yaml).

## Remove it

Delete the namespace, with LibreChat's volumes, accounts, chats, and stored keys:

```bash
kubectl delete namespace "$ns"
```

People's own keys stay open until they expire. Close each with `l8s key close`, by its ID from `l8s key list`.
