# Proposal: shared tools, through the gateway's `/mcp`

**Problem:** A tool is a way out for the data that reaches it. Today's tools keep nothing between calls, or reach the internet for public sessions only ([design.md](../design.md#tools)); one with a label's data, a credential, or side effects needs more.

**Proposal:** The key, never the request, decides which data reaches a tool, through per-label servers, gateway approvals, agents' own keys, and credentials only their tool holds.

**Status:** parts 1 (the Tool resource and code runner) and 3 (the docs fetcher) are built. Parts 2 and 4 are on the [roadmap](../../ROADMAP.md#tools-and-agents), discussed in [issue 53](https://github.com/lemonade-sdk/lemonnetes/issues/53).

## Part 2: per-label instances

Control runs a `perLabel` Tool's server per label in use, creating and removing it as it does engines. For team documents search, each label's documents mount read-only into its own instance, so no server holds two labels' data. A per-call tool's front end keeps nothing between calls.

## Part 4: approvals and agents' keys

### Approvals: the gateway holds the call

A Tool's `approval` is `never`, `always`, or `agent` (calls from an agent's key); the docs fetcher's becomes `agent`. When a rule asks, the gateway holds the call until the person approves, through `l8s approvals`, or inline by MCP elicitation where the client supports it (which Open WebUI and Claude Code versions do is checked first). A timeout refuses. Every decision is audited.

### Agents' keys

- **Sessions** gain an optional agent name and tool list, within the person's clearance; the audit shows "agent X for person Y".
- **Keys** carry the caller's kind, set at issue (`l8s key create --agent NAME [--unattended]`). A Coder workspace's key is supervised by default.
- **Approval rules** may use the kind: always ask for an unattended agent's call; ask a supervised session's person inline.

### Tools that hold a credential

A Tool's credential, such as a search API key, lives in a Secret only its server mounts: not the gateway's, agentgateway's, or another tool's. With each call, the gateway passes the tool a short-lived token naming the person and Session, so the tool can act for them and the audit name them.

## Open

- **Open WebUI holds one key per connection,** so an MCP connection's users all work at its label, scoped by Open WebUI's access control. A key per person needs Open WebUI to send each person's own.
- **MCP's authorization is OAuth 2.1.** Whether a bearer key fits clients expecting it is open. Claude Code and Open WebUI take one in a header.
