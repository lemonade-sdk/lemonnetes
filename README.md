<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/brand/wordmark.dark.svg">
    <img alt="Lemonnetes" src="docs/assets/brand/wordmark.light.svg" width="440">
  </picture>
</h1>

<h3 align="center">Refreshingly orchestrated local AI</h3>

> [!WARNING]
> Lemonnetes is an experimental prototype. Expect breaking changes, and don't rely on Lemonnetes.

One private AI endpoint for your team: Lemonade's easy local models, with Kubernetes' controls and scale.

- **A key per person,** over HTTPS, with each set of data tags on its own engines.
- **One URL for several hosts,** where the gateway spreads the load and routes each conversation back to the engine that holds its cache.
- **Agents and tools, self-hosted:** Claude Code in Coder workspaces, a sandboxed code runner, and an allowlisted docs fetcher.
- **A dashboard** of every host, engine, and request.

**Lemonnetes** is said like the end of Kubernetes, and **l8s** is its short form, as k8s is for Kubernetes.

## Try it

Lemonnetes runs on Linux and Windows, and CI tests both on the CPU on every pull request. See the [requirements](docs/playbooks/lemonade-on-kubernetes.md#requirements).

**On Linux,** you need `sudo`, `curl`, and Helm. Get the CLI, put it on your PATH, and install K3s, AMD's GPU device plugin, and Lemonnetes. Without an AMD GPU, add `--cpu`:

```bash
curl -fsSL -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64
sudo install l8s /usr/local/bin/
l8s install --model Qwen3-4B-Instruct-2507
```

Give alice a key, load it with the gateway's URL and certificate, and say hello:

```bash
l8s user add alice
export L8S_KEY=$(l8s key create --user alice)
eval "$(l8s env)"
echo '{"model": "Qwen3-4B-Instruct-2507", "messages": [{"role": "user", "content": "Hello"}]}' > hello.json
curl --cacert "$L8S_CA" "$OPENAI_BASE_URL/chat/completions" -H "Authorization: Bearer $OPENAI_API_KEY" -H "Content-Type: application/json" -d @hello.json
```

**On Windows,** you need an x64 computer with 16 GB of memory, and [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/), which brings Helm. Engines run on the CPU. The CLI goes on your PATH with no admin rights, and `l8s install` starts Rancher Desktop's Kubernetes:

```powershell
$bin = "$env:LOCALAPPDATA\Programs\l8s"
curl.exe -fsSL --create-dirs -o "$bin\l8s.exe" https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-windows-amd64.exe
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$bin", "User")
$env:Path += ";$bin"
l8s install --model Qwen3-4B-Instruct-2507
```

Windows PowerShell drops the double quotes inside a program's arguments, so the request goes in a file:

```powershell
l8s user add alice
$env:L8S_KEY = l8s key create --user alice
l8s env | Invoke-Expression
Set-Content hello.json '{"model": "Qwen3-4B-Instruct-2507", "messages": [{"role": "user", "content": "Hello"}]}'
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA "$env:OPENAI_BASE_URL/chat/completions" -H "Authorization: Bearer $env:OPENAI_API_KEY" -H "Content-Type: application/json" --data-binary "@hello.json"
```

The first request loads the model, so it's slower. Any OpenAI-compatible app works with the same URL, key, and certificate. The default engine holds 16,384 tokens a request on a GPU, and 4,096 on the CPU, too few for a working Claude Code session: [Host agents with Coder](docs/playbooks/agents-with-coder.md) sets up engines for agents. [Verify the release](docs/playbooks/lemonade-on-kubernetes.md#verify-a-release) to check your download.

## Learn more

- [Run the demo](docs/playbooks/run-the-demo.md): a chat that reads documentation, Claude Code fixing an issue, and the dashboard, on several hosts.
- Playbooks: [Run Lemonade on Kubernetes](docs/playbooks/lemonade-on-kubernetes.md), [Host agents with Coder](docs/playbooks/agents-with-coder.md), [Connect apps](docs/playbooks/connect-apps.md), and [Watch the hosts on a dashboard](docs/playbooks/dashboards.md).
- [How it works, and why](docs/design.md), with the [findings](docs/findings.md) behind it.
- [Security](docs/security.md): how Lemonnetes keeps people's data apart, and the risks it doesn't close.
- [Roadmap](ROADMAP.md): what comes after the first release.

## Contributing

Ask questions and share ideas in an issue or on [Lemonade's Discord](https://discord.gg/5xXzkMu8Zk). [CONTRIBUTING.md](.github/CONTRIBUTING.md) shows how to [run it from a clone](.github/CONTRIBUTING.md#run-it-from-a-clone). Report vulnerabilities as [SECURITY.md](.github/SECURITY.md) says, and follow the [Code of Conduct](.github/CODE_OF_CONDUCT.md).

## License

Lemonnetes is an open-source project, licensed under the [Apache License 2.0](LICENSE).

[THIRD-PARTY.md](THIRD-PARTY.md) lists the third-party code in what each release publishes, and the licenses of the models the docs use.

<p align="center">
  <img alt="Capt. Lemon, the Lemonnetes captain, waving and steering a ship's wheel" title="Capt. Lemon" src="docs/assets/brand/mascot.svg" width="120">
  <br>
  <sub>Made with ❤️ for the open source community.</sub>
</p>
