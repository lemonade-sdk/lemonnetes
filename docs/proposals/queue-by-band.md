# Proposal: the queue by band

**Problem:** Each engine admits 4 running requests and 32 waiting, each for up to 300 s, first come, first served ([design.md](../design.md#bounds-before-and-after-the-key)). So an agent burst fills an engine while a person waits, and one key can hold all 4 slots. A waiting request stays on its engine even when another of its label frees first, and a request whose engine isn't ready gets a 503 at once.

**Proposal:** Each Session gets a band when its key is issued: **interactive**, when a person waits for the answer, whatever the client, or **agent**, for unattended work. The band sets priority, never the route; caps per person bound misuse of an interactive key.

**Status:** on the [roadmap](../../ROADMAP.md#the-gateway), discussed in [issue 30](https://github.com/lemonade-sdk/lemonnetes/issues/30); not built.

## The design

### Admission

Per engine, the gateway tracks running requests, its `--parallel` slots, and one queue of waiters:

- **Interactive first,** with one slot kept for interactive keys on engines with 2 or more.
- **Late binding.** A waiter takes the first slot that frees on any ready engine of its key's exact label and model, interactive first. Per-engine state is kept per replica.
- **The hold.** With no engine ready for its label and model, as while one scales up from zero, a request waits up to 60 seconds, then gets `engine_not_ready`, naming the label and why. SSE comments keep a streamed request open; once they've sent the headers, `engine_not_ready` comes as the stream's error event, as a [cut](live-cuts.md#what-a-cut-looks-like) does.
- **Caps per person** on requests in flight, counting their agents, interactive ahead of agent within the person's share.
- **Fairness within a band** by tokens served, per person, then per Session, with the Virtual Token Counter (Sheng et al., OSDI 2024).
- **One agent prefill at a time** on an engine where interactive work runs or waits. Engines on one GPU split its decode (a sibling engine's decode cost a running chat about 42%, [findings](../findings.md#3-what-does-keeping-labels-apart-cost)), so new agent requests on a host also wait while an interactive request waits there or more than k chats run (k of 0 or 1 measured), with a floor against starvation. This gate is a timing channel: one label's agents can see when another label's people are busy.
- **Bounds.** A prompt longer than the engine's context is refused before it queues. At most 1,024 requests wait, each at most 600 seconds. Past the first bound: 429 `engine_busy` with `Retry-After` (the median wait, at least 1 s). Past the second: 503 `engine_busy`. Since 1,024 waiters can be about 26 minutes of work and OpenAI's SDK retries 429 and 5xx twice, each band's queue is sized by Little's law, sheds early on time in queue, and jitters `Retry-After` by ±50%.
- **Failures.** A failed connection holds the engine out for 10 seconds, and the request returns once to the head of its band without it. Repeated errors eject an engine, with Envoy's outlier-detection parameters.

Every default is a chart value. Once engines cache per Session, requests stick to the engine holding their Session's cache. The gateway exports each engine's demand, running plus waiting, for KEDA to scale engines from zero ([engine pods](engine-pods.md)).

### Why Lemonnetes's own

Nothing upstream waits for a slot among exactly a subset of trusted engines:

- tokio's `Semaphore` and tower's `ConcurrencyLimit` limit one pool.
- The Gateway API Inference Extension returned 503 with the trusted engine full and another idle; llm-d deprecated endpoint subsetting ([issue 3077](https://github.com/llm-d/llm-d-router/issues/3077)).
- llama-gate v0.2.0 counts tokens through llama-server's `/apply-template`, which Lemonade doesn't serve.
- Superfluid replaces Lemonade and shares caches across keys.

The queue ports a prototype's 563-line dispatcher (bands, a kept slot, bounded queues, and expiry) and adds about 500 lines of code and 350 of tests.

### Changes to the resources

- `band` on the Session: `interactive` by default, or `agent`, immutable.
- `parallelism` on the ModelDeployment: 4 by default, passed to the engine's `--parallel`.
- A cap per person on requests in flight, with a chart default, refused as `user_busy`.
- `l8s key create --band agent`.

## Tests

End-to-end on the CPU:

1. **People first under an agent burst:** on an engine with 2 slots and 6 long agent-band streams, an interactive request's first token arrives before every queued agent's, within twice the unloaded time to first token.
2. **It waits for its trusted engine:** with the `finance` engine busy and the `legal` engine idle, a `finance` request waits, then `finance` serves it.
3. **Late binding:** with two busy engines for one label, a waiter goes to whichever frees first.
4. **The bound:** with a small queue cap, the extra request gets 429 with `Retry-After`.
5. **The hold:** a request to an engine scaled to zero waits until it's ready, then is served.
6. **Caps:** a person whose agent-band requests are at their caps still gets the next slot for an interactive request.

## The evidence

On a prototype gateway on a Strix Halo (Qwen3-30B-A3B Q4_0 on Vulkan, 4 slots, prompt caching on), under an agent load with no think time or tool pauses that saturated the engine:

- **Priority:** a chat's first token came in 0.27 s at p50 with it (two runs), against 40–70 s behind the agents without it (statistic and n not recorded).
- **Its cost:** about 1% of the agents' throughput, 77.3 against 78.3 tok/s, from different load drivers on different days.
- **The kept slot:** with 3 shared slots and 1 kept, under a 12-request agent burst, an interactive request started at once, with its first token at 0.44 s, and a second took the next slot ahead of 9 queued agents (single run).

Real sessions are sparser (FreeInference: user idle time 49.1% and tool execution 22.3% of session time, means over sessions) and concentrated (one hospital's chatbot over 14 months: the top 20% of users consumed 69.4% of tokens; InternalGPT, PLOS Digital Health, 2026).

## Open questions

- **Usage counts.** Fairness in tokens needs the engine's counts; Lemonade's Messages route reports 0 for every count in llama.cpp streams until it asks llama-server for usage ([findings](../findings.md#coder-hosted-claude-code-in-a-restricted-container-with-no-lemonnetes-code-and-the-shared-prompt-cache-cut-a-repeated-calls-first-token-from-10150-s-to-0041-s)).
- **The parameters.** The kept slot, the agent floor, k, and the token weights rest on a few saturating runs until real agent load retunes them, such as GitHub Copilot's agent trace replayed beside BurstGPT's chat trace, reporting the p99 worst gap between tokens and tasks per GPU-hour.
- **Separate agent engines:** whether each label needs its own for agents.

## What brings it in

People's first tokens missing the [chat target](../../ROADMAP.md) while agents run, or the audit showing one person holding an engine's 4 running requests while others wait.
