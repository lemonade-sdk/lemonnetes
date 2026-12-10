# Your first hour

This walk-through takes one computer from nothing to a private AI service that two people, alice and bob, share. Each step shows what you should see, so you know it worked. Type the commands in a terminal: bash on Linux, or PowerShell on Windows. Where a block has no PowerShell twin, the same command works in both.

You need what the README's [Try it](../../README.md#try-it) asks for. Steps 3 and 5 run a second engine, so on the CPU, Lemonade's pod then asks for 9,403 MiB of memory. On Windows, WSL gives its VM half the computer's memory, so a 16 GB computer can't hold them. If a step doesn't match what you see, ask on [Lemonade's Discord](https://discord.gg/5xXzkMu8Zk).

## 1. Install

Run the first block of [Try it](../../README.md#try-it), for Linux or Windows. It downloads `l8s`, the Lemonnetes command, and `l8s install` sets up Kubernetes and Lemonnetes, then downloads a model, Qwen3-4B-Instruct-2507, about 2.5 GB. Its last line is:

```text
l8s: installed. Add a person with l8s user add <name>, give that person a key with l8s key create --user <name>, and connect apps with l8s env.
```

Check every part:

```bash
l8s status
```

Each part should be ready:

```text
PART      READY  WHY NOT
Lemonade  1/1
Gateway   1/1
Download  done
```

Below that, one **engine**, a model loaded and ready to answer, serves Qwen3-4B-Instruct-2507 to the `public` tags, with `yes` under READY. `l8s status` exits 1 until everything is ready, and says why not.

## 2. Say hello

Run the second block of [Try it](../../README.md#try-it). Line by line:

- `l8s user add alice` adds a person: `User alice is cleared for public.`
- `l8s key create` gives alice a **key**, a secret that proves a request is alice's: `Issued a key to alice, expiring at <date>. It's shown only once:`. The shell keeps the key in `L8S_KEY`.
- `l8s env` sets the URL of the **gateway**, the front door that checks each key before a model sees the request, and the certificate that proves it's your gateway.
- `curl` sends alice's "Hello" to the model.

The answer is JSON, with the model's reply in `content`:

```text
{"choices":[{"finish_reason":"stop","index":0,"message":{"content":"Hello! How can I assist you today? 😊","role":"assistant"}}], ...
```

A model picks its own words, so yours may differ. A request sent before the model finishes loading waits for it.

## 3. Add a model

List the chart's catalog, the models Lemonnetes can download and check:

```bash
l8s models list
```

Its first lines:

```text
NAME                          DECLARED  ENGINES
Qwen3-0.6B
Qwen3-4B-Instruct-2507        yes       1 of 1 ready
```

Add Qwen3-0.6B, a small, fast model of 365 MiB. Lemonade stops while it downloads:

```bash
l8s models add Qwen3-0.6B
```

`l8s models list` now shows `yes` and `1 of 1 ready` beside Qwen3-0.6B. Ask it, in the same shell as step 2:

```bash
echo '{"model": "Qwen3-0.6B", "messages": [{"role": "user", "content": "Hello"}]}' > hello-small.json
curl --cacert "$L8S_CA" "$OPENAI_BASE_URL/chat/completions" -H "Authorization: Bearer $OPENAI_API_KEY" -H "Content-Type: application/json" -d @hello-small.json
```

```powershell
Set-Content hello-small.json '{"model": "Qwen3-0.6B", "messages": [{"role": "user", "content": "Hello"}]}'
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA "$env:OPENAI_BASE_URL/chat/completions" -H "Authorization: Bearer $env:OPENAI_API_KEY" -H "Content-Type: application/json" --data-binary "@hello-small.json"
```

Its answer also has `reasoning_content`: Qwen3-0.6B thinks aloud before it replies.

## 4. Chat in your browser

Open WebUI is a chat app for the browser. Follow the three steps of [Open WebUI](connect-apps.md#open-webui). They put it in its own **namespace**, a named part of the cluster with its own rules: here, its pods reach only the gateway, the cluster's DNS, and each other, and use a key of alice's.

You should see Open WebUI's page at `http://localhost:8080`. Create the first account, pick a model, and say hello.

## 5. Give bob a key with a label

A **tag** names a kind of data, such as `legal`, and a key's **label** is its set of tags. A key reaches only engines with exactly its label, so legal conversations never share an engine with public ones. Clear bob for `legal`, give bob a key at that label, and list the models it reaches:

```bash
l8s user add bob --clearance legal
export L8S_KEY=$(l8s key create --user bob --label legal)
eval "$(l8s env)"
curl --cacert "$L8S_CA" -H "Authorization: Bearer $OPENAI_API_KEY" "$OPENAI_BASE_URL/models"
```

```powershell
l8s user add bob --clearance legal
$env:L8S_KEY = l8s key create --user bob --label legal
l8s env | Invoke-Expression
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA -H "Authorization: Bearer $env:OPENAI_API_KEY" "$env:OPENAI_BASE_URL/models"
```

The list is empty, since no engine serves `legal` yet:

```text
{"data":[],"object":"list"}
```

Give `legal` an engine. Save this as `engines.yaml`. Its two engines replace the default ones: Qwen3-4B-Instruct-2507 for `public`, and Qwen3-0.6B for `legal`. `ctxSize` is how many tokens, pieces of words, one request may hold:

```yaml
engines:
  - name: chat
    model: Qwen3-4B-Instruct-2507
    tags: []
    ctxSize: 4096
  - name: legal
    model: Qwen3-0.6B
    tags: [legal]
    ctxSize: 4096
```

Upgrade with it:

```bash
l8s install --values engines.yaml
l8s status
```

`l8s status` lists two engines, `lemonade-chat-…` with the tags `public`, and `lemonade-legal-…` with `legal`. Run the `curl` line again, and bob's key reaches Qwen3-0.6B:

```text
{"data":[{"created":…,"id":"Qwen3-0.6B","object":"model","owned_by":"l8s"}],"object":"list"}
```

alice's key now reaches only Qwen3-4B-Instruct-2507.

## 6. Take a key back

List the keys, and close bob's by its ID:

```bash
l8s key list
l8s key close <bob's ID>
```

`l8s key close` prints `Closed key <ID>.` Run the `curl` line again, and the gateway refuses bob's key:

```text
{"error":{"code":"invalid_api_key","message":"send a key that is open and unexpired, as Authorization: Bearer <key> or x-api-key: <key>","type":"l8s"}}
```

## Where next

- [Serve models](models.md): what fits on your GPU, and the Lemonade features that work.
- [Connect apps](connect-apps.md): your own apps, Continue, and n8n.
- [Host agents with Coder](agents-with-coder.md): Claude Code in a browser workspace.
- [Run it on several hosts](several-hosts.md): more computers behind the same URL.
- [Troubleshooting and questions](troubleshooting.md).
