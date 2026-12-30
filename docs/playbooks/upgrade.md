# Upgrade from v0.1.0

Bring a v0.1.0-alpha.1 install up to this release. On v0.1.0-alpha, first follow [v0.1.0-alpha.1's upgrade playbook](https://github.com/lemonade-sdk/lemonnetes/blob/v0.1.0-alpha.1/docs/playbooks/upgrade.md). Here's what changed, and what to do:

- **The gateway's certificate:** a CA the chart makes now signs it, so Python apps on Windows trust it ([why](../design.md#https-and-what-trusting-its-certificate-means)). The upgrade replaces the old one once. Afterwards, run each `l8s connect` again as you first ran it, and restart that namespace's pods; run `deploy/coder/demo.sh` again, which gives Coder's workspaces the new certificate ([Host agents with Coder](agents-with-coder.md)); and run `l8s env` again where apps outside the cluster read `L8S_CA`.
- **`--cache-reuse`:** the chart refuses llama-server's `--cache-reuse` in a model's arguments and in `settings` ([why](../design.md#llamacpps-host-memory-cache-off)). The release keeps the values you gave it, so where they set it, upgrade with `--values` that set those arguments without it, an empty string where none remain, as [Change a setting](lemonade-on-kubernetes.md#change-a-setting) does.

Everything else stays: Users, keys, Open WebUI, Coder, and the models.

## Upgrade in place

Put the new `l8s` where the Quickstart put v0.1.0-alpha.1's, or update it with your package manager, and run `l8s install` again. The release keeps its values and models, so give no other flags, except `--no-k3s` on a cluster l8s didn't install, or one that kept v0.1.0-alpha's networks. If you gave l8s a chart or version with `--chart` or `--version`, which it keeps, give this release's. It ends with `l8s: installed.` Then load the new certificate for apps on your computer:

```bash
arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-linux-$arch
sudo install l8s /usr/local/bin/
l8s install
eval "$(l8s env)"
```

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o "$env:LOCALAPPDATA\Programs\l8s\l8s.exe" https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-windows-amd64.exe
l8s install
l8s env | Invoke-Expression
```

With several hosts, run it on the K3s server; it upgrades the release for its hosts as they are.
