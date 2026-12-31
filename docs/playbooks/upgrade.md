# Upgrade from v0.1.0

Bring a v0.1.0-alpha.1 install up to this release. On v0.1.0-alpha, first follow [v0.1.0-alpha.1's upgrade playbook](https://github.com/lemonade-sdk/lemonnetes/blob/v0.1.0-alpha.1/docs/playbooks/upgrade.md) with that release's chart file, since its `l8s` can't read a chart from the registry: download `lemonnetes-0.1.0-alpha.1.tgz` from [the release](https://github.com/lemonade-sdk/lemonnetes/releases/tag/v0.1.0-alpha.1), and add `--chart ./lemonnetes-0.1.0-alpha.1.tgz` to its `l8s install`. Here's what changed, and what to do:

- **The gateway's certificate:** where the chart makes its own, without cert-manager or `tls.existingSecret`, a CA the chart makes now signs it, so Python apps on Windows trust it ([why](../design.md#https-and-what-trusting-its-certificate-means)). The upgrade replaces the old one once. Afterwards, run `l8s env` again where apps outside the cluster read `L8S_CA`, with `--user <name>` where keys are saved for several people; run each `l8s connect` again as you first ran it, and restart that namespace's pods; and give Coder's workspaces the new certificate with `kubectl -n agents create configmap l8s-ca --from-file=ca.crt=$L8S_CA --dry-run=client -o yaml | kubectl apply -f -` (`$env:L8S_CA` in PowerShell), then `kubectl -n agents rollout restart deployment`. Replace any other copy of the old certificate, and restart apps that loaded it.
- **`--cache-reuse`:** the chart refuses llama-server's `--cache-reuse` in a model's arguments and in `settings` ([why](../design.md#llamacpps-host-memory-cache-off)). The release keeps the values you gave it, so where they set it, upgrade with `--values` that set those arguments without it, an empty string where none remain, as [Change a setting](lemonade-on-kubernetes.md#change-a-setting) does.

Everything else stays: Users, keys, Open WebUI, Coder, and the models.

## Upgrade in place

Start once a release newer than v0.1.0-alpha.1 is published, as the downloads below name. Put the new `l8s` where the Quickstart put v0.1.0-alpha.1's, or update it with your package manager, and run `l8s install` again. The release keeps its values and models, so don't give `--model` or `--values` again, but repeat the host's own flags you installed with: `--cpu`, `--no-k3s`, `--no-panic-reboot`, or `--no-gpu-isolation`. On a cluster that kept v0.1.0-alpha's networks, add `--no-k3s`, and leave out `--no-panic-reboot` and `--no-gpu-isolation`, which l8s then refuses, since they set up only the K3s it installs. If you installed with a chart file, as the step above and v0.1.0-alpha.1's notes say, l8s kept it: first delete the `chart` line, and any `chartVersion` line, from l8s's `config.json`, in `~/.config/l8s` or `%LOCALAPPDATA%\l8s`, so it installs this release's own chart. It ends with `l8s: installed.` Then load the new certificate for apps on your computer:

```bash
arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.2/l8s-linux-$arch
sudo install l8s /usr/local/bin/
l8s install
eval "$(l8s env)"
```

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o "$env:LOCALAPPDATA\Programs\l8s\l8s.exe" https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.2/l8s-windows-amd64.exe
l8s install
l8s env | Invoke-Expression
```

With several hosts, run it on the K3s server; it upgrades the release for its hosts as they are.
