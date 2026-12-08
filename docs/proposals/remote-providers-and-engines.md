# Proposal: remote providers and remote engines

Status: on the [roadmap](../../ROADMAP.md#the-gateway), as cloud models for public data and remote engines, discussed in [issue 35](https://github.com/lemonade-sdk/lemonnetes/issues/35); not built.

## The problem

Some teams want a cloud model for public work, or a trusted outside endpoint for some labels: a company-approved cloud tenant, another team's servers, or Lemonade on Windows for a Windows-only recipe such as Ryzen AI LLM, since pods on Windows get no NPU. The risk is a conversation with tags reaching a third party. A **remote provider** is a public cloud model, for public data only; a **remote engine** is an outside endpoint an admin trusts for named labels.

## Remote providers

### Public by construction

A `RemoteProvider` names an endpoint, a Secret reference, and its models. A CEL rule on the CRD pins its label empty and its endpoint to `https://`, so the API server keeps a provider public. Every dispatch is authorized like an engine's: the request, every retry, and any future router candidate or helper that reads the prompt. A key with tags asking for a provider's model is refused as a model its label doesn't list.

### A deliberate choice, every time

- **Opt-in keys.** A Session field, set at issue and checked at admission, allows provider models, at the providers' own front-door name; other keys are refused them.
- **Named models only.** A provider's models are named `<provider>/<model>`, so public chat reaches a provider only when the person names its model.
- **Busy or down never means the cloud,** for any label: a request for a local model waits in the queue's hold or gets a 503.

### Dispatch

The gateway calls providers itself, with hyper and rustls, starting with OpenAI's chat-completions format. It:

- verifies the provider's certificate against the system's roots or a CA bundle on the resource;
- rebuilds the body from the route's allowlist, with the model renamed and llama.cpp's fields left out;
- sends only `Authorization` (the provider's key), `Content-Type`, `Accept`, `Host`, and `Content-Length`: no client header, label header, Lemonnetes key, or person, Session, or request identifier;
- on OpenAI models whose docs give `prompt_cache_key` separate cache accounting (GPT-5.6 and later, marked per model), sends an HMAC of the Session's ID, which OpenAI documents as helping "prevent cache-hit probing across users"; whether it fully isolates hits isn't tested.

A provider has its own admission, under the queue's caps per person. A failed connection, a 429, or a 503 holds it out for its `Retry-After`, or 10 seconds, during which its models get a 503 at once; its waiters count against its own cap, so an internet outage removes only its models. A certificate that doesn't verify holds it out before any byte goes out, a 401 or 403 passes on with no retry, and no request falls back to another destination.

### Keys for providers

One Secret in the release's namespace holds each provider's shared key and optional personal keys, which override it for one person; without one, the shared key applies, never another destination. The gateway mounts the Secret read-only, without `subPath`, and rereads it, so a new key needs no restart. The gateway's ServiceAccount has no rights on Secrets. Anyone who can create a Pod in the release's namespace can read the Secret; operators can't.

`l8s provider add` reads the key from standard input, writes the Secret, and creates the resource, with no option for tags; `l8s provider key set <provider> --user <person>` adds or replaces a personal key the same way. The operator sees each personal key, until [keys are encrypted to each person](../../ROADMAP.md#the-gateway).

### Only the gateway reaches providers

Only the gateway gets egress, on 443 to the registered endpoints. NetworkPolicy matches addresses, so a provider with stable published ranges gets an `ipBlock` (Anthropic's "will not change without notice"), and others an egress proxy in its own namespace that admits only the registered host names (OpenAI publishes none). [The DNS allowlist](dns-allowlist.md) closes DNS as a way out.

### Lemonade's cloud recipe stays blocked

Lemonade's cloud recipe calls providers from Lemonade's pod, which serves several labels, keeps their keys in its environment, passes session headers on, and lists cloud models to every client. So the gateway routes neither `/v1/cloud/*` nor `/v1/install`, and Lemonade's configuration names no providers.

### Why Lemonnetes's own

Cloud gateways fall back on errors, and none pins a destination to public data: LiteLLM v1.111.1 falls back "to the default pool if one exists", Portkey v1.15.2 on any non-2xx by default, and Agent Router v1.3.0 on 5xx. The provider side is about 1,000 lines, tests included.

### Proved by a recorder

A recording proxy fronts an OpenAI-compatible stand-in, llama-server outside the cluster, registered as a provider. With the tagged engines offline, every route runs with tagged keys whose conversations, headers, and fields such as `traceparent`, `user`, `safety_identifier`, and `prompt_cache_key` carry a canary per tag; none may reach the recorder, and one public call proves it listens. Also: a tag or an `http://` endpoint is refused at admission; a key without the opt-in is refused a provider's model; a blackholed, then hung, stand-in leaves local requests unaffected; and `provider key set` needs no restart.

### What stays accepted

[security.md](../security.md) states these once providers exist:

- a provider sees, and could alter, every public conversation sent to it;
- an `ipBlock` admits every host in the provider's ranges, shared cloud and CDN ranges included;
- a stolen provider key reads what the provider keeps under it: at OpenAI, Responses API state for 30 days, files, and batches;
- a provider's Lemonnetes users share its per-organization prompt cache;
- a personal key links its person at the provider;
- a compromised gateway can send to its own account at the same provider;
- a wrong-key send on an opted-in key reaches a third party.

## Remote engines

A `RemoteEngine` is its own kind, so a provider's manifest never carries tags. An admin trusts each for named labels; its isolation can't be checked, so its status shows `remote-unverified`. Each has a pinned certificate, a credential in a Secret, a readiness URL the gateway polls, and a stated cache-isolation promise: no prefix cache shared across conversations, or a per-conversation salt such as vLLM's `cache_salt`. It works as a provider does, without the empty-label rule. A remote Lemonade, which serves no TLS, sits behind a TLS terminator. Other formats come later, for both kinds.

## The evidence

Design analysis; demand isn't measured. Published: of 17 API providers tested from California in September and October 2024, 8 cached prompts and 7 shared their caches globally across users, OpenAI's text-embedding-3-small API among them, since patched; Anthropic's Claude 3 Haiku and OpenAI's GPT-4o mini APIs shared them per organization (Gu et al., ICML 2025, arXiv 2502.07776). Providers' documentation read on 2026-12-01: OpenAI's prompt-caching guide, and Anthropic's and OpenAI's pages on IP addresses.

## Open questions

- Which recording proxy fronts the stand-in; it must terminate TLS with a test-supplied CA and record each request's headers and body.
- The first-byte timeout for providers.
- Workload identity federation, which OpenAI and Anthropic both offer, in place of stored keys.
- Bounding the team's shared token quota at a provider.
- Whether Lemonade's router, once adopted, may list provider models (the rules above say no).

## What brings it in

A team asking for cloud models on public data, or needing an outside endpoint or a Windows-only recipe for a label.
