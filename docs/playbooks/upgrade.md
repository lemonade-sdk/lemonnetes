# Upgrade from v0.1.0

Bring a v0.1.0-alpha.1 install up to this release. On v0.1.0-alpha, first follow [v0.1.0-alpha.1's upgrade playbook](https://github.com/lemonade-sdk/lemonnetes/blob/v0.1.0-alpha.1/docs/playbooks/upgrade.md). Here's what changed, and what to do:

- **The gateway's certificate:** a CA the chart makes now signs it, so Python apps on Windows trust it ([why](../design.md#https-and-what-trusting-its-certificate-means)). The upgrade replaces the old one once: afterwards, run `l8s connect` again for each app namespace and restart its pods, and `l8s env` again where apps outside the cluster read `L8S_CA`.
- **`--cache-reuse`:** the chart refuses llama-server's `--cache-reuse` in a model's arguments and in `settings` ([why](../design.md#llamacpps-host-memory-cache-off)), so remove it from your values first.

Everything else stays: Users, keys, Open WebUI, Coder, and the models.

## Upgrade in place

In the folder with v0.1.0-alpha.1's `l8s`, download the new one over it, and run `l8s install` again, with the flags you installed with, such as `--cpu` or `--no-k3s`. It ends with `l8s: installed.` Then load the new certificate for apps on your computer:

```bash
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-linux-amd64 && chmod +x l8s
./l8s install
eval "$(./l8s env)"
```

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s.exe https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-windows-amd64.exe
.\l8s.exe install
.\l8s.exe env | Invoke-Expression
```
