# Proposal: live cuts and honest stream endings

**Problem:** Revocation refuses a key's new requests at once, but an answer already streaming runs to its end: minutes, for Claude Code ([design.md](../design.md#revocation)). And a client whose stream the engine ends early, but cleanly, sees no error; only the audit log sees the ending.

**Proposal:** Cut live requests, and report streams that end early.

**Status:** on the [roadmap](../../ROADMAP.md#the-gateway), discussed in [issue 31](https://github.com/lemonade-sdk/lemonnetes/issues/31); not built.

## The design

### Delivering a cut

Control gains a change signal and a re-check:

- **The signal** fires whenever a Session, User, clearance, ModelDeployment, Model, or Node changes, a session expires, or a watch fails.
- **The re-check** returns every open request that no longer passes, with its reason, by the checks a request's end already runs.

A cutter task in the gateway waits for the signal, marks the change seen, calls the re-check, and cancels each returned request's token. Since the mark comes first, a change during the re-check triggers another.

A cut is a third way a request ends, beside completed and failed, under the same lock, so each still ends once. The gateway registers each request's cut handle when control opens it, before dispatch: every cut finds its stream, and a request cut before dispatch never streams. The [queue by band](queue-by-band.md) attaches its slot to the same handle, so a cut frees it.

### What a cut looks like

The gateway inserts a cut's event between two engine events, as it does its Messages API pings. The stream ends with its format's error event, never a [whole ending](#honest-endings):

- **Chat completions:** `data: {"error":{"message":"…","type":"access_revoked","code":"<reason>"}}`, with no `data: [DONE]`. OpenAI's Python SDK raises `APIError` on a chunk that carries `error`.
- **Responses API:** `event: error`, with `{"type":"error","code":"<reason>","message":"…","sequence_number":<next>}`, and no `response.completed` or `response.incomplete`.
- **Messages API:** an `error` event, and no `message_stop`.

A cut before the headers go out, or of an unstreamed answer, is a 403 `access_revoked`. Either way, the gateway closes its connection to the engine.

### Honest endings

A stream is whole only on its format's last event:

- **Chat completions:** `[DONE]` after a chunk with `finish_reason` set.
- **Responses API:** `response.completed`, or `response.incomplete` (an early stop, such as at `max_output_tokens`), passed on with its status and `incomplete_details.reason`.
- **Messages API:** `message_stop`.

Any other ending sends the client an `engine_stream_truncated` error event.

On chat completions and the Responses API, Lemonade sends `: ping` every second while a response is open, so silence means Lemonade or its host is gone; their idle timeout drops from 60 seconds to 10. The Messages API keeps its 10 minutes, since Lemonade sends nothing there while the engine reads the prompt.

### Size

About 100 lines of control code, 280 of gateway, 570 of unit and concurrency tests, and 150 of end-to-end tests.

## Tests

End-to-end on the CPU, on every distribution and streaming route:

1. **Revoked mid-stream:** deleting the User ends the stream with `user_revoked`, no success event, within 5 s.
2. **Expired mid-stream:** a Session expiring 20 s ahead ends its stream with `session_expired` within 3 s of expiry.
3. **Closed mid-stream:** deleting the Session ends the stream with `session_closed`.
4. **Clearance narrowed:** dropping the tag from the person's clearance ends the stream with the clearance's reason.
5. **Engine replaced:** deleting the stream's ModelDeployment cuts it.
6. **The engine stops:** its generated-token count doesn't grow from the cut to 5 s later.
7. **Lemonade killed:** deleting its pod with no grace period ends the stream with `engine_stream_truncated`.
8. **An unstreamed answer** revoked while generating gets 403 `access_revoked`.
9. **No mixed answers:** 64 concurrent requests, each echoing its own nonce, a third cut and a third dropped by the client; every chunk matches its request.

Then, on the GPU, with 200 samples per route in each of 5 blocks, reporting p50, p99, and the maximum: time from a revocation to the stream's end, tokens generated after a cut, a revoked key's refusal time, and time from `l8s key create` to the key's first use.

## The evidence

On a prototype gateway on a Strix Halo, with Qwen3-30B-A3B Q4_0 on Vulkan and a different control design:

- **A narrowed clearance** cut a live stream 11–22 ms after control applied the change (n not recorded), and 312–962 ms after an operator's `kubectl patch`, `kubectl` included (six runs).
- **A killed engine's** stream ended as `engine_stream_truncated` 0.84 s after one SIGTERM to its llama-server; the engine reloaded 8.8 s after it (one run).
- **A second host** stopped with `k3s-killall.sh` had its 3 streams end the same way 0.9 s after (two runs).

Cuts follow a signal, not a poll: with control in the gateway's process, handing it a change took a median of 25–52 µs, against 193 ms polling every 200 ms (8 runs of 21 revocations each, a debug build with no engine). agentgateway documents that "a request that is already in flight when you delete a key can still complete", and Envoy Gateway checks a request once.

## Open questions

- **Does Lemonade stop generating when the gateway closes the connection?** Test 6 answers it; if not, the queue counts the slot until the engine finishes. In [Lemonade issue 3719](https://github.com/lemonade-sdk/lemonade/issues/3719), a dropped stream stopped, but a dropped unstreamed request ran on to 3,000 tokens and held the next request for 60.4 s (Lemonade 2026.39.1). At v2026.48.3, Lemonade's rules require the abort on OpenAI's routes, not on its Messages route.
- **A hung engine under a live Lemonade goes undetected,** since Lemonade keeps sending `: ping`. Lemonade's health report missed a stopped engine for 37.1 s (Lemonade 2026.47.1), since its watchdog checks only whether the process exited; a TCP connect to the engine's port every 500 ms caught the same stop in 0.84 s.
- **Staleness per kind.** Control refuses everything within 80 s of one stalled watch, so a stall in one kind of resource would cut every stream.

## What brings it in

A team policy that sets a revocation bound below an answer's output time, or the first revocation with a stream open.
