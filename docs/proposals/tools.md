# Proposal: shared tools, through the gateway's `/mcp`

Status: discussed in [issue 53](https://github.com/lemonade-sdk/lemonnetes/issues/53). Parts 1 (the Tool resource and the code runner) and 3 (the docs fetcher) are built, as [design.md](../design.md#tools) describes. This page covers parts 2 and 4, on the [roadmap](../../ROADMAP.md#tools-and-agents).

## The problem

A tool is a way out for the data that reaches it, so the key decides which data reaches a tool, never the request. The built tools keep nothing between calls, or reach the internet for public sessions only; a tool with a label's data, a credential, or side effects needs more.

## Part 2: per-label instances

Control runs one instance of a `perLabel` Tool's server for each label in use, creating and removing it as it does engines. Team documents search works this way, with each label's documents mounted read-only into its own instance, so no tool server holds two labels' data; a per-call tool's front end keeps nothing between calls.

## Part 4: approvals and agents' keys

### Approvals: the gateway holds the call

The Tool gains an `approval` field: `never`, `always`, or `agent`, for calls from a key issued to an agent; the docs fetcher's becomes `agent`. Under a rule that asks, the gateway holds the call until the person approves it, through `l8s approvals` or inline through MCP elicitation where the client supports it (which versions of Open WebUI and Claude Code do is checked first). A timeout refuses, and every decision is audited.

### Agents' keys

A Session gains an optional agent name and tool list, never wider than the person's clearance, and the audit shows "agent X for person Y". The key carries the caller's kind, set at issue, as in `l8s key create --agent NAME [--unattended]`; a Coder workspace's key is supervised by default. Approval rules may depend on it: always ask for an unattended agent's call, and ask a supervised session's person inline.

### Tools that hold a credential

A Tool's credential, such as a search API's key, lives in a Secret only its own server mounts, never the gateway, agentgateway, or another tool. For each call, the gateway also passes the tool a short-lived token naming the person and the Session, so the tool can act for that person and the audit can name them.

## Open

- **Open WebUI holds one key per connection,** so everyone using an MCP connection works at its key's label, scoped by Open WebUI's access control; a key per person would need Open WebUI to send each person's own.
- **MCP's authorization is OAuth 2.1;** whether a bearer key fits clients that expect it is open. Claude Code and Open WebUI take a bearer key in a header.
