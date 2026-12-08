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

Runs on Linux with K3s and an AMD GPU, and on Windows with Rancher Desktop, both tested in CI on the CPU on every pull request. On Windows, the `l8s.exe` CLI runs natively in PowerShell, and engines run on the CPU for now. Linux needs `sudo`, `curl`, and Helm; Windows needs an x64 computer with 16 GB of memory, and Rancher Desktop installed first, which brings Helm. The [requirements](docs/playbooks/lemonade-on-kubernetes.md#requirements) say more.

On Linux, `l8s install` installs K3s and AMD's GPU device plugin, then Lemonnetes, from the chart of the CLI's own release. Without an AMD GPU, add `--cpu` to the install:

```bash
curl -fsSL -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64 && chmod +x l8s
./l8s install --model Qwen3-4B-Instruct-2507
./l8s user add alice
export L8S_KEY=$(./l8s key create --user alice) && eval "$(./l8s env)"
curl --cacert "$L8S_CA" "$OPENAI_BASE_URL/chat/completions" -H "Authorization: Bearer $OPENAI_API_KEY" -H "Content-Type: application/json" -d '{"model": "Qwen3-4B-Instruct-2507", "messages": [{"role": "user", "content": "Hello"}]}'
```

On Windows, with Rancher Desktop installed, `l8s install` starts its Kubernetes, and Rancher Desktop serves the gateway at `localhost`:

```powershell
curl.exe -fsSL -o l8s.exe https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-windows-amd64.exe
.\l8s.exe install --model Qwen3-4B-Instruct-2507
.\l8s.exe user add alice
$env:L8S_KEY = .\l8s.exe key create --user alice; .\l8s.exe env | Invoke-Expression
[IO.File]::WriteAllText("$env:TEMP\l8s-hello.json", '{"model": "Qwen3-4B-Instruct-2507", "messages": [{"role": "user", "content": "Hello"}]}')
curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA "$env:OPENAI_BASE_URL/chat/completions" -H "Authorization: Bearer $env:OPENAI_API_KEY" -H "Content-Type: application/json" --data-binary "@$env:TEMP\l8s-hello.json"
```

The first request loads the model, so it takes longer. Any OpenAI-compatible app connects with the same URL, key, and certificate. The default engine holds 16,384 tokens a request on a GPU, and 4,096 on the CPU, which fits Claude Code's first request on a GPU but not a working session: [Host agents with Coder](docs/playbooks/agents-with-coder.md) sets the engines coding agents need. To check what you downloaded, [verify the release](docs/playbooks/lemonade-on-kubernetes.md#verify-a-release).

## Learn more

- [Run the demo](docs/playbooks/run-the-demo.md): a chat that reads documentation, Claude Code fixing an issue, and the dashboard, on several hosts.
- Playbooks: [Run Lemonade on Kubernetes](docs/playbooks/lemonade-on-kubernetes.md), [Host agents with Coder](docs/playbooks/agents-with-coder.md), [Connect apps](docs/playbooks/connect-apps.md), and [Watch the hosts on a dashboard](docs/playbooks/dashboards.md).
- [How it works, and why](docs/design.md), with the [findings](docs/findings.md) behind it.
- [Security](docs/security.md): how Lemonnetes keeps people's data apart, and the risks it doesn't close.
- [Roadmap](ROADMAP.md): what comes after the first release.

## Contributing

Questions and ideas are welcome in an issue or on [Lemonade's Discord](https://discord.gg/5xXzkMu8Zk). See [CONTRIBUTING.md](.github/CONTRIBUTING.md), which also shows how to [run it from a clone](.github/CONTRIBUTING.md#run-it-from-a-clone), report vulnerabilities as [SECURITY.md](.github/SECURITY.md) describes, and follow the [Code of Conduct](.github/CODE_OF_CONDUCT.md).

## License

Lemonnetes is an open-source project, licensed under the [Apache License 2.0](LICENSE).

[THIRD-PARTY.md](THIRD-PARTY.md) lists the third-party code in what each release publishes, and the licenses of the models the docs use.

<p align="center">
  <img alt="Capt. Lemon, the Lemonnetes captain, waving and steering a ship's wheel" title="Capt. Lemon" src="docs/assets/brand/mascot.svg" width="120">
  <br>
  <sub>Made with ❤️ for the open source community.</sub>
</p>
