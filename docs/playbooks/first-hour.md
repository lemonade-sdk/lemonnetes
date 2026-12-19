# Your first hour

This walk-through takes one computer from nothing to a private AI service that two people, alice and bob, share. Each step shows what you should see, so you know it worked. Type the commands in a **terminal**, the window where you type commands: bash on Linux, which Ubuntu opens with Ctrl+Alt+T, or PowerShell on Windows, from the Start menu. Where a block has no PowerShell twin, the same command works in both.

A few words you'll meet: a **GPU**, the graphics chip, runs models fast, and without one they run more slowly on the **CPU**. **Kubernetes** starts programs, restarts them when they stop, and spreads them across computers; **K3s** is a small Kubernetes, and **Helm** installs software into it. `curl` downloads files, and `sudo` runs a command as the computer's administrator, asking for your password. If a step doesn't match what you see, or a word is new, ask in the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw).

Steps 3 and 5 run a second engine, so on the CPU, Lemonade's pod then asks for 10,284 MiB of memory. On Windows, with WSL at the 10 GB step 1 gives it, skip step 3 and the `engines.yaml` part of step 5.

## 1. Install

Pick the computer that becomes the host, the one that runs Lemonade. `l8s`, the Lemonnetes command, installs Kubernetes and Lemonnetes there, then downloads a model, Qwen3-4B-Instruct-2507-GGUF, about 2.5 GB. Behind a corporate proxy, set `HTTPS_PROXY` and `NO_PROXY` first, as [that section](lemonade-on-kubernetes.md#behind-a-corporate-proxy) says. To check your download, [verify the release](lemonade-on-kubernetes.md#verify-a-release).

### On Linux

You need Linux on x86-64, or on Arm with `--cpu`, with `sudo`, `curl`, Helm 3.14.0 or later, and WireGuard in the kernel, as in Linux 5.6 and later ([requirements](lemonade-on-kubernetes.md#requirements)). Without Helm, download its release for your computer's architecture, check its SHA-256, and install it:

```bash
arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o helm.tar.gz https://get.helm.sh/helm-v4.3.3-linux-$arch.tar.gz
case $arch in amd64) sum=6cdf79e68da335e67f615c89c9ff090ff4733dbfef5ee8fd5f93ffbdd7460656 ;; arm64) sum=4df87b2eb63600185b960efb3eb16524e4cc50a0165555943639fae4ca462637 ;; esac
echo "$sum  helm.tar.gz" | sha256sum -c
tar -xzf helm.tar.gz --strip-components=1 linux-$arch/helm
sudo install helm /usr/local/bin/
```

Put the CLI on your PATH, and install K3s, AMD's GPU device plugin, and Lemonnetes. Without an AMD GPU, add `--cpu`:

```bash
arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-$arch
sudo install l8s /usr/local/bin/
l8s install --model Qwen3-4B-Instruct-2507-GGUF
```

Like any Kubernetes node, the computer then reboots about 10 s after a kernel panic or oops. On one that others share, add `--no-panic-reboot`, so it hangs instead ([why](../security.md#the-clusters-own-hardening)).

### On Windows

You need an x64 computer with 16 GB of memory, and [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/), which brings Helm. Engines run on the CPU. Rancher Desktop's Kubernetes runs in WSL, which gets half the computer's memory, and the install asks it for 7,826 MiB. So with 16 GB, first give WSL 10 GB: put `memory=10GB` under `[wsl2]` in `%UserProfile%\.wslconfig`, and run `wsl --shutdown`. With too little, `l8s install` says so while it waits. The CLI goes on your PATH with no admin rights, and `l8s install` starts its Kubernetes:

```powershell
$bin = "$env:LOCALAPPDATA\Programs\l8s"
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --create-dirs -o "$bin\l8s.exe" https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-windows-amd64.exe
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$bin", "User")
$env:Path += ";$bin"
l8s install --model Qwen3-4B-Instruct-2507-GGUF
```

For Tab to complete `l8s`'s commands and flags, run `l8s completions powershell | Out-String | Invoke-Expression`. In your profile, the file `$PROFILE` names, it loads in each new PowerShell once the execution policy allows scripts, as after `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`: a Windows client's default, Restricted, runs no profile.

### With a package manager

A package manager can install `l8s` in place of the download, before `l8s install`:

- **apt or dnf:** on Debian or Ubuntu, `curl -fsSLO --retry 5 --retry-all-errors --connect-timeout 20 https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64.deb && sudo apt install ./l8s-linux-amd64.deb`; on Fedora, `sudo dnf install https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64.rpm`. For an Arm computer, use the `arm64` files. Both install `l8s`'s completions for bash, zsh, and fish, and `man l8s`.
- **Homebrew,** on a Mac or Linux: `brew tap lemonade-sdk/lemonnetes https://github.com/lemonade-sdk/lemonnetes`, then `brew install lemonade-sdk/lemonnetes/l8s`, with its completions and `man l8s`.
- **Scoop,** on Windows: `scoop bucket add lemonnetes https://github.com/lemonade-sdk/lemonnetes`, then `scoop install lemonnetes/l8s`.
- **krew,** on Linux, as `kubectl l8s`: `kubectl krew index add lemonnetes https://github.com/lemonade-sdk/lemonnetes`, then `kubectl krew install lemonnetes/l8s`.

Homebrew, Scoop, and krew update it with each release.

### Check every part

Along the way, `l8s install` prints Helm's notes, a summary the chart writes for administrators, with commands this walk-through covers, so skip them. While the model downloads, the terminal may sit quiet for several minutes. The download is done when the install prints its last line:

```text
l8s: installed. Add a person with l8s user add <name>, give that person a key with l8s key create --user <name>, and connect apps with l8s env.
```

Check every part:

```bash
l8s status
```

Each part should be ready. On the CPU, it prints:

```text
HOST                  READY  DEVICES  GPU MEMORY USED
l8s-gs-control-plane  yes             none in Lemonade's pod

PART      READY  WHY NOT
Lemonade  1/1
Gateway   1/1
Download  done

ENGINE                                                HOST                  MODEL                        TAGS    CONTEXT  LOADED  RUNNING  WAITING  LONGEST WAIT  READY  WHY NOT
lemonade-qwen3-4b-instruct-2507-gguf-ccfe24-c3c39a68  l8s-gs-control-plane  Qwen3-4B-Instruct-2507-GGUF  public  4096     no      0/4      0        0s            yes

Gateway certificate: expires 2029-03-14; renew from 2029-02-12
```

Your host's name differs, and with a GPU, DEVICES and GPU MEMORY USED name it. The last table lists each **engine**, a model ready to answer, here Qwen3-4B-Instruct-2507-GGUF for the `public` tags. LOADED turns `yes` shortly after READY, once the model is in memory. `l8s status` exits 1 until everything is ready, and says why not.

## 2. Say hello

Give alice a key, load the gateway's URL and certificate, and say hello. On Linux, curl reads the key on its input, so it stays out of the process list other people on the computer see:

```bash
l8s user add alice
export L8S_KEY=$(l8s key create --user alice)
eval "$(l8s env)"
echo '{"model": "Qwen3-4B-Instruct-2507-GGUF", "messages": [{"role": "user", "content": "Hello"}]}' > hello.json
printf 'Authorization: Bearer %s\n' "$OPENAI_API_KEY" | curl --cacert "$L8S_CA" "$OPENAI_BASE_URL/chat/completions" -H @- -H "Content-Type: application/json" -d @hello.json
```

Windows PowerShell drops double quotes in a program's arguments, so the request goes in a file, and curl.exe reads the key from the environment:

```powershell
l8s user add alice
$env:L8S_KEY = l8s key create --user alice
l8s env | Invoke-Expression
Set-Content hello.json '{"model": "Qwen3-4B-Instruct-2507-GGUF", "messages": [{"role": "user", "content": "Hello"}]}'
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA --variable '%OPENAI_API_KEY' --expand-header 'Authorization: Bearer {{OPENAI_API_KEY}}' "$env:OPENAI_BASE_URL/chat/completions" -H "Content-Type: application/json" --data-binary "@hello.json"
```

Line by line:

- `l8s user add alice` adds a person: `User alice is cleared for public.`
- `l8s key create` gives alice a **key**, a secret that proves a request is alice's: `Issued a key to alice, expiring at <date>. It's shown only once:`. The terminal keeps the key in `L8S_KEY`.
- `l8s env` sets the URL of the **gateway**, the front door that checks each key before a model sees the request, and the certificate that proves it's your gateway.
- `curl` sends alice's "Hello" to the model.

The answer is JSON, a text format for data, with the model's reply in `content`:

```text
{"choices":[{"finish_reason":"stop","index":0,"message":{"content":"Hello! How can I assist you today? 😊","role":"assistant"}}], ...
```

A model picks its own words, so yours may differ. A request sent before the model finishes loading waits for it.

The key is gone when you close the terminal, so save it in a file:

```bash
(umask 077; printf '%s\n' "$L8S_KEY" > ~/alice.key)
```

```powershell
Set-Content $HOME\alice.key $env:L8S_KEY
```

The file holds alice's key in plain text in your home folder: anyone who can read it, such as the computer's administrators, can act as alice. Delete it when you're done. In a new terminal, load it again:

```bash
export L8S_KEY=$(cat ~/alice.key)
eval "$(l8s env)"
```

```powershell
$env:L8S_KEY = Get-Content $HOME\alice.key
l8s env | Invoke-Expression
```

## 3. Add a model

List the catalog, the models Lemonnetes knows how to download and check, with each one's size and the memory an engine of it takes:

```bash
l8s models catalog
```

Among its lines:

```text
NAME                                        RECIPE      FILES     ON THE CPU    ON A GPU       LEMONADE LABELS
Qwen3-0.6B-GGUF                             llamacpp    0.4 GiB   2.6 GiB       7.4 GiB        chat, reasoning
Qwen3-4B-Instruct-2507-GGUF                 llamacpp    2.4 GiB   7.1 GiB       11.4 GiB       chat, tool-calling
```

Add Qwen3-0.6B-GGUF, a small, fast model. Lemonade keeps serving while it downloads. Once the command returns, a request for the new model waits at the gateway until Lemonade has registered it:

```bash
l8s models add Qwen3-0.6B-GGUF
```

`l8s models list` lists the models your install serves:

```text
NAME                         DECLARED  ENGINES
Qwen3-4B-Instruct-2507-GGUF  yes       1 of 1 ready
Qwen3-0.6B-GGUF              yes       1 of 1 ready
```

Ask the new one, with alice's key loaded:

```bash
echo '{"model": "Qwen3-0.6B-GGUF", "reasoning_effort": "high", "messages": [{"role": "user", "content": "Hello"}]}' > hello-small.json
printf 'Authorization: Bearer %s\n' "$OPENAI_API_KEY" | curl --cacert "$L8S_CA" "$OPENAI_BASE_URL/chat/completions" -H @- -H "Content-Type: application/json" -d @hello-small.json
```

```powershell
Set-Content hello-small.json '{"model": "Qwen3-0.6B-GGUF", "reasoning_effort": "high", "messages": [{"role": "user", "content": "Hello"}]}'
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA --variable '%OPENAI_API_KEY' --expand-header 'Authorization: Bearer {{OPENAI_API_KEY}}' "$env:OPENAI_BASE_URL/chat/completions" -H "Content-Type: application/json" --data-binary "@hello-small.json"
```

Its answer also has `reasoning_content`: asked with a `reasoning_effort`, Qwen3-0.6B-GGUF thinks aloud before it replies. Without one, it answers at once ([why](models.md#thinking-and-sampling)).

## 4. Chat in your browser

Open WebUI is a chat app for the browser. It runs in the **cluster**, the computers Kubernetes manages, here just this one, in its own **namespace**, a named part of the cluster with its own rules: Open WebUI reaches the gateway, and nothing outside the cluster.

Its steps use `kubectl` and Helm, and a settings file from Lemonnetes. On Linux, point `kubectl` and Helm at your cluster, then download the file where the steps look for it:

```bash
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --create-dirs -o deploy/open-webui/values.yaml https://raw.githubusercontent.com/lemonade-sdk/lemonnetes/v0.1.0-alpha/deploy/open-webui/values.yaml
```

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --create-dirs -o deploy/open-webui/values.yaml https://raw.githubusercontent.com/lemonade-sdk/lemonnetes/v0.1.0-alpha/deploy/open-webui/values.yaml
```

Then, in the same terminal, run steps 1 and 2 of [Open WebUI](connect-apps.md#open-webui). `l8s connect` gives Open WebUI a key of alice's, and prints an `env:` block for people building apps; Open WebUI's settings file already has it, so skip it.

In place of its step 3, open a second terminal for the port-forward, which serves Open WebUI at `localhost` while it runs:

```bash
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
kubectl -n open-webui port-forward svc/open-webui 8080:80
```

```powershell
kubectl -n open-webui port-forward svc/open-webui 8080:80
```

It prints `Forwarding from 127.0.0.1:8080 -> 8080`. If it prints only a `[::1]` line, or an error, another program has port 8080: press Ctrl+C, run it again with `18080:80`, and use port 18080 below. Open `http://localhost:8080`, create the first account, which administers Open WebUI, pick a model, and say hello. Leave the port-forward running while you chat.

## 5. Give bob a key with a label

A **tag** names a kind of data, such as `legal`, and a key's **label** is its set of tags. A key reaches only engines with exactly its label, so legal conversations never share an engine with public ones. Clear bob for `legal`, give bob a key at that label, and list the models it reaches:

```bash
l8s user add bob --clearance legal
export L8S_KEY=$(l8s key create --user bob --label legal)
eval "$(l8s env)"
printf 'Authorization: Bearer %s\n' "$OPENAI_API_KEY" | curl --cacert "$L8S_CA" -H @- "$OPENAI_BASE_URL/models"
```

```powershell
l8s user add bob --clearance legal
$env:L8S_KEY = l8s key create --user bob --label legal
l8s env | Invoke-Expression
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA --variable '%OPENAI_API_KEY' --expand-header 'Authorization: Bearer {{OPENAI_API_KEY}}' "$env:OPENAI_BASE_URL/models"
```

The list is empty, since no engine serves `legal` yet:

```text
{"data":[],"object":"list"}
```

Give `legal` an engine. In a text editor, save this as `engines.yaml`, in the folder your terminal is in. Its two engines replace the default ones: Qwen3-4B-Instruct-2507-GGUF for `public`, and Qwen3-0.6B-GGUF for `legal`. `ctxSize` is how many tokens, pieces of words, one request may hold:

```yaml
engines:
  - name: chat
    model: Qwen3-4B-Instruct-2507-GGUF
    tags: []
    ctxSize: 4096
  - name: legal
    model: Qwen3-0.6B-GGUF
    tags: [legal]
    ctxSize: 4096
```

Upgrade with it. `--allow-removal` lets it replace the default engines, which l8s otherwise refuses to remove:

```bash
l8s install --values engines.yaml --allow-removal
l8s status
```

`l8s status` lists two engines, `lemonade-chat-…` with the tags `public`, and `lemonade-legal-…` with `legal`. Run the `curl` line again, and bob's key reaches Qwen3-0.6B-GGUF:

```text
{"data":[{"created":…,"id":"Qwen3-0.6B-GGUF","object":"model","owned_by":"l8s"}],"object":"list"}
```

alice's key now reaches only Qwen3-4B-Instruct-2507-GGUF.

## 6. Take a key back

List the keys:

```bash
l8s key list
```

It lists alice's two, the terminal's and Open WebUI's, and bob's:

```text
ID                                                                USER   LABEL   EXPIRES
ab9199f586f0386cc741c75953f1c31f03d3d32e756693b3011f97566e6bda9f  bob    legal   2027-01-09T21:27:29Z
bb0c372d38917db2a981bc5d3a15d31e1cbf82f18a5909bf94b9a5ae56756ffd  alice  public  2027-01-09T21:19:42Z
edc77a4daa78f9b1b96f69864778d09cf66612bb8cd625d2b445f0f2c46e7f73  alice  public  2027-01-09T21:17:26Z
```

Close bob's by its whole ID, copied from your own list. Select it with the mouse; Ubuntu's terminal copies with Ctrl+Shift+C, and pastes with Ctrl+Shift+V:

```bash
l8s key close ab9199f586f0386cc741c75953f1c31f03d3d32e756693b3011f97566e6bda9f
```

It prints `Closed key ab9199f586f0386cc741c75953f1c31f03d3d32e756693b3011f97566e6bda9f.` Run the `curl` line again, and the gateway refuses bob's key:

```text
{"error":{"code":"invalid_api_key","message":"send a key that is open and unexpired, as Authorization: Bearer <key> or x-api-key: <key>","type":"l8s"}}
```

## Good to know

- **Reboots and updates:** K3s and Lemonnetes start again with the computer, but a port-forward doesn't. To update, put a newer release's `l8s` on your PATH, and run `l8s install` again: a newer CLI installs its own release's chart.
- **From other computers:** apps must use an address the gateway's certificate names, such as the host's own, or a Tailscale name you add to `tls.dnsNames` ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key)).
- **Open WebUI's volume** holds its accounts and chats, so back it up. Models download again.
- **A VM with its GPU passed through,** as on Proxmox, isn't tested.
- **Coming from Lemonade:** [How it compares with Lemonade on its own](lemonade-on-kubernetes.md#how-it-compares-with-lemonade-on-its-own). **From Kubernetes:** [Run it on other distributions](other-distributions.md), and [design.md](../design.md).

## Where next

- [Serve models](models.md): what fits on your GPU, and the Lemonade features that work.
- [Connect apps](connect-apps.md): your own apps, Continue, and n8n.
- [Host agents with Coder](agents-with-coder.md): Claude Code in a browser workspace.
- [Run it on several hosts](several-hosts.md): more computers behind the same URL.
- [Troubleshooting and questions](troubleshooting.md).
- [Uninstall](lemonade-on-kubernetes.md#uninstall), and remove Open WebUI as [its section](connect-apps.md#open-webui) ends by saying.
