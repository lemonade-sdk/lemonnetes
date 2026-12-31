# Quickstart

This walk-through takes one computer from nothing to a private AI service that two people, alice and bob, share. Each step shows what you should see, so you know it worked. Type the commands in a **terminal**: bash on Linux, which Ubuntu opens with Ctrl+Alt+T, zsh on a Mac, in the Terminal app, or PowerShell on Windows, from the Start menu. A bash block works in zsh too, and where one has no PowerShell twin, the same command works in PowerShell.

A few words you'll meet: a **GPU**, the graphics chip, runs models fast, and without one they run more slowly on the **CPU**. **Kubernetes** starts programs, restarts them when they stop, and spreads them across computers; **K3s** is a small Kubernetes, and **Helm** installs software into it. `curl` downloads files, and `sudo` runs a command as the computer's administrator, asking for your password. If a step doesn't match what you see, or a word is new, ask in the [Lemonnetes channel on Lemonade's Discord](https://discord.gg/Gw8EJc8fXw).

## 1. Install

Pick the computer that becomes the host, which runs Lemonade. `l8s`, the Lemonnetes command, installs Kubernetes and Lemonnetes there, then downloads a model, Qwen3-4B-Instruct-2507-GGUF, about 2.5 GB. Behind a corporate proxy, set `HTTPS_PROXY` and `NO_PROXY` first, as [that section](lemonade-on-kubernetes.md#behind-a-corporate-proxy) says. To check your download, [verify the release](lemonade-on-kubernetes.md#verify-a-release).

### On Linux

You need Linux on x86-64, or on Arm with `--cpu`, with `sudo`, `curl`, and Linux 5.6 or later ([requirements](lemonade-on-kubernetes.md#requirements)).

Put the CLI on your PATH, and install K3s, AMD's GPU device plugin, and Lemonnetes. Without an AMD GPU, add `--cpu`:

```bash
arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-linux-$arch
sudo install l8s /usr/local/bin/
l8s install
```

Like any Kubernetes node, the computer then reboots about 10 s after a kernel panic or oops. On one that others share, add `--no-panic-reboot`, so it hangs instead ([why](../security.md#the-clusters-own-hardening)).

### On Windows

You need an x64 computer with 16 GB of memory, and [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/); then open a new PowerShell, which finds its `rdctl`. Engines run on the CPU. Rancher Desktop's Kubernetes runs in WSL, which gets half the computer's memory, and the install asks it for 6,704 MiB. So with 16 GB, first give WSL 10 GB: put `memory=10GB` under `[wsl2]` in `%UserProfile%\.wslconfig`, and run `wsl --shutdown`. With too little, `l8s install` says so while it waits. The CLI goes on your PATH with no admin rights, and `l8s install` starts its Kubernetes:

```powershell
$bin = "$env:LOCALAPPDATA\Programs\l8s"
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --create-dirs -o "$bin\l8s.exe" https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-windows-amd64.exe
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$bin", "User")
$env:Path += ";$bin"
l8s install
```

For Tab completion, add `l8s completions powershell | Out-String | Invoke-Expression` to your [PowerShell profile](https://learn.microsoft.com/powershell/module/microsoft.powershell.core/about/about_profiles).

### On a Mac

You need a Mac with Apple silicon or an Intel chip, macOS 13 or later, and 16 GB of memory. Engines run on the CPU; on Apple silicon, only `llamacpp` models run, such as this walk-through's. Until the next release, whose CLI installs on a Mac, install from a clone. Its script installs what's missing, Xcode's command line tools, Homebrew, Rust, and [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/); gives Rancher Desktop's virtual machine enough memory; builds `l8s` onto your PATH; runs `l8s install`; and gives you a key and says hello:

```bash
git clone https://github.com/lemonade-sdk/lemonnetes
cd lemonnetes
bash .github/scripts/install-mac.sh
```

Run it again after a failure, and it skips what's done; it logs to `mac-report/install.log`. Add `--model Qwen3-0.6B-GGUF` for a smaller model, or `--dry-run` to stop before Rancher Desktop starts and see what `l8s install` would do. On a network that re-signs HTTPS, as a corporate TLS inspection does, the model's download trusts the CAs your organization added to the Mac's keychains; if the script says it found none, add `--trust-ca FILE`, with the network's root certificate in PEM.

From the next release, Homebrew or a download installs the CLI instead, beside [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/), whose Kubernetes runs in a virtual machine. `l8s install` finds Rancher Desktop's `rdctl` in the app, so you needn't open it first or open a new terminal. On its first start, `l8s install` gives the virtual machine 10 GB on a 16 GB Mac, or half the memory of a Mac with 24 GB or more, and has Rancher Desktop start at login, in the background. It never shrinks a virtual machine you already set up; if yours has too little for the model, `l8s install` stops and says the `rdctl start --virtual-machine.memory-in-gb=` command that resizes it. Install Rancher Desktop with `brew install --cask rancher`, or from its site; then Homebrew puts the CLI on your PATH, with its zsh completions:

```bash
brew tap lemonade-sdk/lemonnetes https://github.com/lemonade-sdk/lemonnetes
brew install lemonade-sdk/lemonnetes/l8s
l8s install
```

An install that takes 30 seconds or more ends with a notification, so you can switch to another window while it downloads. Once Open WebUI runs, as [Chat in your browser](#4-chat-in-your-browser) installs it, `l8s open` opens it in your browser.

Without Homebrew, download the CLI, `l8s-macos-arm64`, or `l8s-macos-amd64` on an Intel Mac, and put it on your PATH:

```bash
arch=$(uname -m | sed 's/x86_64/amd64/')
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-macos-$arch
chmod +x l8s
sudo install -d /usr/local/bin
sudo install l8s /usr/local/bin/
l8s install
```

The CLI isn't notarized yet, so if you download it in a browser instead, macOS refuses to open it, saying Apple could not verify it is free of malware; `sudo xattr -d com.apple.quarantine /usr/local/bin/l8s` lets it run. For Tab completion without Homebrew, add `autoload -Uz compinit && compinit` and `source <(l8s completions zsh)` to `~/.zshrc`.

### With a package manager

A package manager can install `l8s` in place of the download, before `l8s install`:

- **apt or dnf:** on Debian or Ubuntu, `curl -fsSLO --retry 5 --retry-all-errors --connect-timeout 20 https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-linux-amd64.deb && sudo apt install ./l8s-linux-amd64.deb`; on Fedora, `sudo dnf install https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-linux-amd64.rpm`. For an Arm computer, use the `arm64` files. Both install `l8s`'s completions for bash, zsh, and fish, and `man l8s`.
- **Homebrew,** on Linux, or on a Mac from the next release: `brew tap lemonade-sdk/lemonnetes https://github.com/lemonade-sdk/lemonnetes`, then `brew install lemonade-sdk/lemonnetes/l8s`, with its completions and `man l8s`.
- **Scoop,** on Windows: `scoop bucket add lemonnetes https://github.com/lemonade-sdk/lemonnetes`, then `scoop install lemonnetes/l8s`.

Homebrew and Scoop update it with each release.

### Check every part

While the model downloads, the terminal may sit quiet for several minutes. It's done when the install prints its next steps:

```text
l8s: installed. Give alice a key, and say hello:
```

Check every part:

```bash
l8s status
```

Each part should be ready. On the CPU:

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

Your host's name differs, and with a GPU, DEVICES and GPU MEMORY USED name it. The last table lists each **engine**, a model ready to answer: here Qwen3-4B-Instruct-2507-GGUF, for the `public` tags. LOADED turns `yes` shortly after READY, once the model is in memory. If a part isn't ready, WHY NOT says why.

## 2. Say hello

Give alice a key, and say hello through the gateway with it, in either shell:

```bash
l8s user add alice
l8s key create --user alice
l8s chat "Hello"
```

Line by line:

- `l8s user add alice` adds a person: `User alice is cleared for public.`
- `l8s key create` gives alice a **key**, a secret that proves a request is alice's, and saves it in a file only you can read: `Issued a key to alice, expiring at <date>, saved for l8s env in <path>, readable only by you.`
- `l8s chat` sends alice's "Hello", with her saved key, to the **gateway**, the front door that checks each key before a model sees the request, and prints the model's answer as it comes:

```text
Hello! How can I assist you today? 😊
```

A model picks its own words, so yours may differ. A request sent before the model finishes loading waits for it.

Apps on your computer take the gateway's URL, alice's key, and the certificate that proves it's your gateway from `l8s env`: run `eval "$(l8s env)"`, or `l8s env | Invoke-Expression` in PowerShell, in their terminal ([Connect apps](connect-apps.md)). The saved file holds alice's key in plain text: anyone who can read it, such as the computer's administrators, can act as alice. `l8s key close` deletes it with the key.

## 3. Add a model

List the catalog, the models Lemonnetes knows how to download and check, with each one's size and the memory an engine of it takes:

```bash
l8s models catalog
```

Among its lines:

```text
NAME                                        RECIPE      FILES     ON THE CPU    ON A GPU    LEMONADE LABELS
Qwen3-0.6B-GGUF                             llamacpp    0.4 GiB   1.7 GiB       8.9 GiB     chat, reasoning
Qwen3-4B-Instruct-2507-GGUF                 llamacpp    2.4 GiB   5.9 GiB       12.9 GiB    chat, tool-calling
```

Add Qwen3-0.6B-GGUF, a small, fast model. Lemonade keeps serving while it downloads. Once the command returns, a request for the new model waits at the gateway until Lemonade has registered it:

```bash
l8s models add Qwen3-0.6B-GGUF
```

`l8s models list` names the models your install declares, then those it serves, then their engines. It begins:

```text
Declared: Qwen3-4B-Instruct-2507-GGUF, Qwen3-0.6B-GGUF

NAME                                           SERVED AS                    RECIPE    APPROVED  AVAILABLE  AGE
lemonade-qwen3-0.6b-gguf-748be709              Qwen3-0.6B-GGUF              llamacpp  []        True       2m
lemonade-qwen3-4b-instruct-2507-gguf-1f753630  Qwen3-4B-Instruct-2507-GGUF  llamacpp  []        True       14m
```

Ask the new one:

```bash
l8s chat --model Qwen3-0.6B-GGUF "Hello"
```

## 4. Chat in your browser

Open WebUI is a chat app for the browser. It runs in the **cluster**, the computers Kubernetes manages, here just this one, in its own **namespace**, a named part of the cluster with its own rules: Open WebUI reaches the gateway, and nothing outside the cluster.

Its steps use `kubectl` and Helm. On Windows and a Mac, Rancher Desktop's need no setup, so skip the `export` lines here and below. On Linux, point them at your cluster, and put the Helm `l8s` fetched on your `PATH`:

```bash
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
export PATH=${XDG_CACHE_HOME:-$HOME/.cache}/l8s/helm-v4.3.3:$PATH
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

It prints `Forwarding from 127.0.0.1:8080 -> 8080`; if not, see [The port-forward fails](troubleshooting.md#the-port-forward-fails). Open `http://localhost:8080`, create the first account, which administers Open WebUI, pick a model, and say hello. Leave the port-forward running while you chat. Later, `l8s open` does both: it serves Open WebUI at `http://localhost:8080` through Kubernetes's API, as `l8s forward` serves the gateway, and opens it in your browser, until Ctrl-C.

## 5. Give bob a key with a label

A **tag** names a kind of data, such as `legal`, and a key's **label** is its set of tags. A key reaches only engines with exactly its label, so legal conversations never share an engine with public ones. Clear bob for `legal`, give bob a key at that label, and list the models it reaches, in either shell:

```bash
l8s user add bob --clearance legal
l8s key create --user bob --label legal
l8s chat --user bob --list
```

It says the key reaches no model yet, since no engine serves `legal`.

Give `legal` an engine. In a text editor, save this as `engines.yaml`, in the folder your terminal is in. Its two engines replace the default ones: Qwen3-4B-Instruct-2507-GGUF for `public`, and Qwen3-0.6B-GGUF for `legal`. `ctxSize` is how many tokens, pieces of words, one request may hold. On the CPU, an engine without one gets 4,096, so agents such as Claude Code need an engine declared with 16,384 or more ([Size engines](models.md#size-engines)):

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

`l8s status` lists two engines, `lemonade-chat-…` with the tags `public`, and `lemonade-legal-…` with `legal`. Run `l8s chat --user bob --list` again, and bob's key reaches `Qwen3-0.6B-GGUF`. alice's key now reaches only Qwen3-4B-Instruct-2507-GGUF.

## 6. Take a key back

List the keys:

```bash
l8s key list
```

It lists alice's two, the terminal's and Open WebUI's, and bob's:

```text
NAME                                                              USER   LABEL       EXPIRES                AGE
ab9199f586f0386cc741c75953f1c31f03d3d32e756693b3011f97566e6bda9f  bob    ["legal"]   2027-01-09T21:27:29Z   3m
bb0c372d38917db2a981bc5d3a15d31e1cbf82f18a5909bf94b9a5ae56756ffd  alice  []          2027-01-09T21:19:42Z   11m
edc77a4daa78f9b1b96f69864778d09cf66612bb8cd625d2b445f0f2c46e7f73  alice  []          2027-01-09T21:17:26Z   13m
```

Remove bob, which closes every key bob holds. To close one key, `l8s key close` takes its ID, the NAME in the list, or its first 8 characters or more:

```bash
l8s user remove bob
```

It prints `Removed User bob, and closed all of bob's keys.`, and deletes bob's saved key. An app still holding one of bob's keys gets the gateway's refusal:

```text
{"error":{"code":"invalid_api_key","message":"send a key that is open and unexpired, as Authorization: Bearer <key> or x-api-key: <key>","param":null,"type":"invalid_request_error"}}
```

## Good to know

- **Reboots and updates:** on Linux, Lemonnetes starts again with the computer; on Windows and a Mac, once Rancher Desktop starts. A port-forward doesn't. To update, follow the [upgrade playbook](upgrade.md).
- **From other computers:** apps must use an address the gateway's certificate names, such as the host's own, or a name you add to `tls.dnsNames` ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key)).
- **Open WebUI's volume** holds its accounts and chats, so back it up. Models download again.
- **Coming from Lemonade:** [How it compares](../compare.md). **From Kubernetes:** [Run it on other distributions](other-distributions.md), and [design.md](../design.md).

## Where next

- [Serve models](models.md): what fits on your GPU, and the Lemonade features that work.
- [Connect apps](connect-apps.md): your own apps, Continue, and n8n.
- [Host agents with Coder](agents-with-coder.md): Codex and Claude Code in a browser workspace.
- [Run it on several hosts](several-hosts.md): more computers behind the same URL.
- [Troubleshooting and questions](troubleshooting.md).
- [Uninstall](lemonade-on-kubernetes.md#uninstall), and remove Open WebUI as [its section](connect-apps.md#open-webui) ends by saying.
