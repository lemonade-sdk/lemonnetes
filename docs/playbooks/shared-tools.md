# Give keys shared tools

With tools on, the gateway serves MCP at `/mcp`. Each key sees and calls only the tools approved for every one of its tags ([how they work](../design.md#tools)). There are two:

- **The code runner** runs each call's program in its own sandbox: Python, or a script for BusyBox's `sh`, with BusyBox's commands, such as `cat`, `sed`, `awk`, and `grep`. Sandboxes have no network, so a program can't install packages. `tools.codeRunner.sandbox.image` points at another image with `python3`, `sh`, `cat`, and `sleep`.
- **The docs fetcher** reads the sites you list, for keys with no tags only.

## Turn tools on

1. Install agent-sandbox v1.0.12 once, as a cluster admin, in Git Bash on Windows. Download and check its release manifest:

   ```bash
   curl -fsSL --retry 5 --retry-all-errors -O https://github.com/kubernetes-sigs/agent-sandbox/releases/download/v1.0.12/sandbox-with-extensions.yaml
   echo "1fe83dff2536a643edf7d001c4585d77155176f6d570204f408159d9ac9d0fe5  sandbox-with-extensions.yaml" | sha256sum -c
   ```

   It prints `sandbox-with-extensions.yaml: OK`. Pin the controller's image by digest, and apply:

   ```bash
   image=registry.k8s.io/agent-sandbox/agent-sandbox-controller:v1.0.12
   digest=sha256:b0ee91a42129919179baf5f429979fee3ab1a3dac6855110b4648a6ff4b44103
   sed "s#image: $image\$#&@$digest#" sandbox-with-extensions.yaml > agent-sandbox.yaml
   kubectl apply --server-side -f agent-sandbox.yaml
   kubectl -n agent-sandbox-system patch deploy agent-sandbox-controller -p '{"spec":{"template":{"spec":{"securityContext":{"runAsNonRoot":true,"seccompProfile":{"type":"RuntimeDefault"}},"containers":[{"name":"agent-sandbox-controller","securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}}]}}}}'
   kubectl -n agent-sandbox-system create configmap agent-sandbox-config --from-literal=allowed-label-domains=l8s.lemonade-server.ai
   kubectl label namespace agent-sandbox-system l8s.lemonade-server.ai/on-server=true
   kubectl -n agent-sandbox-system rollout restart deploy/agent-sandbox-controller
   ```

   The patch lets agent-sandbox's controller, which runs as a user other than root, start under restricted Pod Security, which K3s enforces where `l8s install` installs it. The ConfigMap lets the code runner label each sandbox's pod `l8s.lemonade-server.ai/caller-kind`. Without it, each call fails after a minute, with agent-sandbox's reason. On [several hosts](several-hosts.md), the namespace's label keeps the controller, whose token creates pods in every namespace, on the K3s server. Installed before the chart, restart it again after the chart's install.

   Each sandbox gets its own user namespace, as an agent's workspace does, so nodes need what [Host agents with Coder](agents-with-coder.md#run-the-demo) lists for it: Linux 6.3 or later and containerd 2.0 or later. On kind and minikube, also mount a whole sysfs on each node, as `deploy/coder/demo.sh` does, or every sandbox fails with `mounting "sysfs"`.

2. Turn tools on, with the tags whose data the code runner may receive. Without tags, it serves only keys with no tags. Save this as `tools.yaml`:

   ```yaml
   tools:
     enabled: true
     codeRunner:
       approvedFor: [finance]
   ```

   Install with it:

   ```bash
   l8s install --no-k3s --values tools.yaml
   kubectl -n lemonade get tools
   ```

   `get tools` shows each Tool's tags and readiness. `kubectl -n lemonade describe tool code-runner` says whom it serves, or why control refuses it. To change a Tool's tags, run `kubectl -n lemonade delete tool code-runner`, then install with the new ones.

   If you apply a [namespace admin](other-distributions.md#install-as-a-namespace-admin)'s cluster-scoped objects, apply them again with these values.

   On [several hosts](several-hosts.md), agentgateway, the code runner, the docs fetcher, and their sandboxes and proxy run on the server.

3. Give alice a key and the certificate, as [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 5 says, with the key in `L8S_KEY`. `l8s env` prints the tools' URL as `L8S_MCP_URL`. The code runner's tool is `code-runner_run`.
   - **Claude Code:** run these in the shell that starts it:

     ```bash
     export L8S_KEY=<the key>
     eval "$(l8s env)"
     claude mcp add --transport http -s user l8s "$L8S_MCP_URL" --header 'Authorization: Bearer ${L8S_KEY}'
     ```

     On Windows, in PowerShell:

     ```powershell
     $env:L8S_KEY = '<the key>'
     l8s env | Invoke-Expression
     claude mcp add --transport http -s user l8s $env:L8S_MCP_URL --header 'Authorization: Bearer ${L8S_KEY}'
     ```

     The single quotes leave `${L8S_KEY}` for Claude Code to expand, so its configuration holds no key. Then `claude mcp list` shows the server connected, as with Claude Code 2.1.334. `${ANTHROPIC_AUTH_TOKEN}` gets a 401, since Claude Code leaves credential variables empty in MCP headers. In a Coder workspace from the agents playbook's [template](../../deploy/coder/template/main.tf), `L8S_KEY` is already set, and the tools are at `$ANTHROPIC_BASE_URL/mcp`.

   - **Open WebUI,** 0.6.31 or newer: in Settings, Admin, Integrations, External Tool Servers, add a connection of type MCP (Streamable HTTP). Give it the ID `l8s`, the URL, and Bearer auth with the key. [Connect apps](connect-apps.md#open-webui)' values turn `ENABLE_PERSISTENT_CONFIG` off, so Open WebUI forgets the connection when it restarts. Add it again then. Everyone using it works at its key's tags. Use its access control to limit it to the people cleared for those tags.

4. To let keys with no tags read documentation, list the sites the docs fetcher may read. Save this as `docs-fetch.yaml`:

   ```yaml
   tools:
     docsFetch:
       hosts: [kubernetes.io, helm.sh, docs.github.com]
   ```

   `kubernetes.io` matches that host alone, and `*.kubernetes.io` every name under it. With no sites, the default, there's no docs fetcher, and nothing reaches the internet for it. Install with it. The released chart pins the docs fetcher's image on ghcr.io by digest:

   ```bash
   l8s install --no-k3s --values docs-fetch.yaml
   ```

   The tool, `docs-fetch_fetch`, names the listed sites in its description. It fetches a page over HTTPS and returns it as Markdown, 5,000 characters at a time. A page the site's robots.txt disallows comes back as an error. On kubernetes.io and helm.sh, the Markdown keeps no links. A model reaches another page only by a URL it knows, or with the `raw` argument, for HTML. The tool doesn't search. docs.github.com's search answers a fetch in JSON, such as `https://docs.github.com/api/search/v1?query=workflow%20syntax&version=free-pro-team@latest&language=en&client_name=lemonnetes`. kubernetes.io's and helm.sh's searches run only in the browser.

## Add a tool of your own

Run its MCP server as a Deployment and Service in the gateway's namespace, speaking MCP's streamable HTTP. Label its pods `l8s.lemonade-server.ai/tool-server: "true"`, so agentgateway reaches them. Give it its own NetworkPolicy for what else it reaches. agentgateway calls it by its absolute name, `<service>.<namespace>.svc.<cluster domain>.` with the trailing dot, so a server that checks the Host header must accept that name. Then declare it:

```yaml
apiVersion: l8s.lemonade-server.ai/v1alpha1
kind: Tool
metadata: {name: notes}
spec:
  server: {service: {name: notes}, port: 8000, path: /mcp}
  capabilities: {internet: false}
  approvedFor: [finance]
  isolation: perCall
  tools: [search_notes]
  descriptions:
    search_notes: Searches finance's notes by keyword.
  inputSchemas:
    search_notes:
      type: object
      properties:
        keyword: {type: string, description: The word to search for.}
      required: [keyword]
```

Its tools appear as `notes_<tool>`. `tools` names the server's tools the Tool approves: agentgateway lists and calls no other, so a tool the server adds or renames later stays hidden and refused until you create a new Tool that names it. `descriptions` and `inputSchemas` give each of those tools the description and the JSON Schema of its arguments that a model reads in place of the server's own, so a server can't rewrite what an approved tool says. agentgateway lists each tool with only those and its name, and drops the instructions a server sends when a session starts. State the schema the server takes, as its `tools/list` shows it. Both can change in place. A tool with `internet: true` serves only keys with no tags, whatever its own tags. Control refuses `isolation: perLabel` unless `internet: true`. Nothing checks `internet` or `isolation`: they're your claims. Your NetworkPolicy decides what the server reaches, and a server that keeps anything between calls, declared `perCall`, carries one label's data into another's answers.
