# Give keys shared tools

Turn on the gateway's shared tools, served as MCP at `/mcp`, and add them to Claude Code or Open WebUI. Each key sees and calls only the tools approved for every one of its tags ([how they work](../design.md#tools)). There are two:

- **The code runner** runs each call's Python or BusyBox `sh` script in its own sandbox, with no network, so it can't install packages. `tools.codeRunner.sandbox.image` points at another image with `python3`, `sh`, `cat`, and `sleep`.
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
   kubectl -n agent-sandbox-system create configmap agent-sandbox-config --from-literal=allowed-label-domains=l8s.lemonade-server.ai --dry-run=client -o yaml | kubectl apply -f -
   kubectl label namespace agent-sandbox-system l8s.lemonade-server.ai/on-server=true --overwrite
   kubectl -n agent-sandbox-system rollout restart deploy/agent-sandbox-controller
   ```

   The patch lets the controller start under restricted Pod Security, as `l8s install`'s K3s enforces. The ConfigMap lets the code runner label each sandbox's pod; without it, each call fails after a minute. The label keeps the controller on the K3s server of [several hosts](several-hosts.md). Installed before the chart, restart the controller again after the chart's install. The steps run again over an existing install. Sandboxes need Linux 6.3 or later and containerd 2.0 or later, for [user namespaces](agents-with-coder.md#run-the-demo). On kind and minikube, also mount a whole sysfs on each node, as `deploy/coder/demo.sh` does.

2. Turn tools on, with the tags whose data the code runner may receive; without tags, it serves only keys with no tags. Save this as `tools.yaml`, and install with it:

   ```yaml
   tools:
     enabled: true
     codeRunner:
       approvedFor: [finance]
   ```

   ```bash
   l8s install --no-k3s --values tools.yaml
   kubectl -n lemonade get tools
   ```

   `get tools` shows each Tool's tags and readiness, and `kubectl -n lemonade describe tool code-runner` says why one isn't ready. To change its tags, delete it with `kubectl -n lemonade delete tool code-runner`, and install again. With a [namespace admin](other-distributions.md#install-as-a-namespace-admin)'s install, apply the cluster-scoped objects again with these values.

3. Give alice a key and the certificate, as [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 5 says. `l8s env` prints the tools' URL as `L8S_MCP_URL`, and the code runner's tool is `code-runner_run`.
   - **Claude Code:** run these in the shell that starts it:

     ```bash
     export L8S_KEY=<the key>
     eval "$(l8s env)"
     claude mcp add --transport http -s user l8s "$L8S_MCP_URL" --header 'Authorization: Bearer ${L8S_KEY}'
     ```

     ```powershell
     $env:L8S_KEY = '<the key>'
     l8s env | Invoke-Expression
     claude mcp add --transport http -s user l8s $env:L8S_MCP_URL --header 'Authorization: Bearer ${L8S_KEY}'
     ```

     The single quotes leave `${L8S_KEY}` for Claude Code to expand, so its configuration holds no key. `claude mcp list` then shows the server connected, as with Claude Code 2.1.358. In a Coder workspace from the agents playbook's [template](../../deploy/coder/template/main.tf), `L8S_KEY` is already set, and the tools are at `$ANTHROPIC_BASE_URL/mcp`.

   - **Open WebUI,** 0.6.31 or newer: in Settings, Admin, Integrations, External Tool Servers, add a connection of type MCP (Streamable HTTP), with the ID `l8s`, the URL, and Bearer auth with the key. With [Connect apps](connect-apps.md#open-webui)' values, Open WebUI forgets the connection when it restarts, so add it again then. Everyone using it works at its key's tags, so limit it to the people cleared for them.

4. List the sites the docs fetcher may read for keys with no tags, in `docs-fetch.yaml`:

   ```yaml
   tools:
     docsFetch:
       hosts: [kubernetes.io, helm.sh, docs.github.com]
   ```

   `kubernetes.io` matches that host alone, and `*.kubernetes.io` every name under it. With no sites, the default, there's no docs fetcher. Install with it:

   ```bash
   l8s install --no-k3s --values docs-fetch.yaml
   ```

   The tool, `docs-fetch_fetch`, fetches a page over HTTPS, and returns it as Markdown, 5,000 characters at a time. It honors the site's robots.txt, and doesn't search.

## Add a tool of your own

1. Run its MCP server as a Deployment and Service in the gateway's namespace, speaking MCP's streamable HTTP.
2. Label its pods `l8s.lemonade-server.ai/tool-server: "true"`, so agentgateway reaches them, and give it its own NetworkPolicy for what else it reaches. A server that checks the Host header must accept `<service>.<namespace>.svc.<cluster domain>.`, with the trailing dot.

Then declare it:

```yaml
apiVersion: l8s.lemonade-server.ai/v1alpha1
kind: Tool
metadata: {name: notes}
spec:
  server: {serviceName: notes, port: 8000, path: /mcp}
  capabilities: {internet: false}
  approvedFor: [finance]
  isolation: PerCall
  tools:
    - name: search_notes
      description: Searches finance's notes by keyword.
      inputSchema:
        type: object
        properties:
          keyword: {type: string, description: The word to search for.}
        required: [keyword]
```

Its tools appear as `notes_<tool>`.

- **`tools`** names the server's tools the Tool approves. agentgateway lists and calls no other, so a tool the server adds or renames stays hidden until a new Tool names it.
- **Each tool's `description` and `inputSchema`** replace the server's own, so a server can't rewrite what an approved tool says; agentgateway also drops the instructions a server sends when a session starts. State the schema the server takes, as its `tools/list` shows it. Both can change in place.
- **`internet` and `isolation`** are your claims; nothing checks them. A tool with `internet: true` serves only keys with no tags, and Kubernetes refuses `isolation: PerLabel` unless `internet: true`. A server that keeps anything between calls, declared `PerCall`, carries one label's data into another's answers.
