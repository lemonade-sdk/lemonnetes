# What we measured, and how far to trust it

The measurements Lemonnetes's design rests on, for anyone checking the evidence: ours, an earlier private prototype's, and published studies', grouped by the question each answers. Each finding gives its device, evidence, conditions, limits, and grade.

## At a glance

The headline findings, each with its grade. Every question's section below lists all of its findings.

- **[Speed alone](#on-a-strix-halos-gpu-with-the-engine-alone-qwen3-4b-decodes-at-7019-toks-and-qwen3-30b-a3b-at-8000-toks-after-a-2k-token-prompt-after-a-16k-token-prompt-the-first-token-takes-16157-s-and-19974-s):** on a Strix Halo's GPU, Qwen3-4B decodes at 70.19 tok/s and Qwen3-30B-A3B at 80.00 after a 2K-token prompt. *Replicated.*
- **[GPU memory](#on-a-strix-halo-the-gpus-memory-is-system-memory-capped-at-625-gib-and-lemonades-default-context-fills-it):** GTT is capped at 62.5 GiB, and Lemonade's default context fills it. *One session.*
- **[Busy agents](#busy-agents-slow-the-engine-even-when-they-move-no-memory-and-more-when-they-do):** 48 busy agents cut decode to 0.506–0.740 of the engine alone; an engine CPU weight of 10,000 and a 16-CPU agent cap [won back](#cpu-priority-for-the-engine-and-a-cpu-cap-on-the-agents-recover-part-of-the-loss-at-a-cost-to-the-agents) 1.229 times. *Replicated.*
- **[Prompts told by timing](#a-shared-engine-tells-one-person-whether-another-person-sent-a-given-prompt):** a shared engine read a correct guess at another person's prompt in 28.0–41.1 ms, a wrong one in 931–1,152 ms. *One session.*
- **[An engine per label](#each-labels-engine-holds-its-own-copy-of-the-models-weights):** a second copy of the weights, 3,645 MiB for Qwen3-4B. *One session.*
- **[GPU memory Kubernetes misses](#on-a-strix-halo-kubernetes-doesnt-see-the-gpus-memory):** an engine's 40,155 MiB of GTT raised its pod's `memory.current` 158 MiB. *One session.*
- **[Claude Code through the gateway](#through-the-gateway-on-a-strix-halos-gpu-with-claude-codes-answers-capped-qwen36-35b-a3b-passed-15-of-15-tasks-at-each-of-four-settings-and-never-compacted-in-60-runs):** on Qwen3.6-35B-A3B, 15 of 15 tasks at each of four settings, with no compaction in 60 runs. *One session, randomized.*
- **[The owner's desktop](#under-busy-agents-and-an-engine-664-of-the-owners-frames-ran-more-than-1-ms-late-until-the-owners-session-got-a-higher-cpu-weight):** 66.4% of a synthetic desktop's frames ran over 1 ms late beside busy agents, and 3.8% with `CPUWeight=10000` on the owner's session. *Replicated.*
- **[Agent workloads](#agent-calls-carry-56210-to-122100-prompt-tokens-at-the-median-and-most-of-each-prompt-repeats-the-previous-calls):** agent calls carry 56,210 to 122,100 prompt tokens at the median, most repeated from the previous call. *Published.*
- **[The gateway's cost](#on-a-strix-halos-gpu-the-gateway-added-07-ms-at-the-median-to-a-streamed-requests-first-event-tls-handshake-included):** 0.7 ms at the median to a streamed first event, TLS handshake included. *One session.*
- **[Several hosts](#over-1-gbe-a-25-gb-model-reached-three-hosts-in-66-s-at-once-from-the-registry-and-a-host-in-24-s-from-another-host):** over 1 GbE, a 2.5 GB model reached three hosts at once in 66 s. *One session.*

Most measurements come from one Strix Halo; [What we haven't measured](#what-we-havent-measured) lists the gaps. [design.md](design.md) applies these findings, and roadmap items' measurements live with their [proposals](../ROADMAP.md).

## How to read this page

**Grades**, strongest first: **replicated**, randomized blocks of fresh engine starts with 95% intervals; **one session**, one start per condition in a fixed order, with no measured run-to-run noise, so a few percent isn't resolved (one condition's time to first token differed 7–10% between two sessions on one day), and no correction for multiple comparisons (one small difference in section 1's 96-row flag sweep isn't an effect); **prototype**, an earlier private prototype, 2026-11-18 to 2026-11-20, mostly single runs; **published**, others' numbers under their conditions, named by source; **derived**, our arithmetic from measurements or a model's configuration; and **design**, a property of how Lemonnetes is built, checked by tests.

**Devices.** A finding's device is the Strix Halo's GPU unless it names another:

- **The Strix Halo:** a Ryzen AI Max+ 395 with 16 cores and 32 threads, a Radeon 8060S GPU (gfx1151), an XDNA 2 NPU, and 128 GB of unified memory, 125 GiB of it visible to Linux. "Its CPU" means no GPU in use.
- **The W7900 host:** a Ryzen 7 8700G with 60 GB and a Radeon Pro W7900 (gfx1100, 48 GB of VRAM); its CPU's Radeon 780M (gfx1103) is a second GPU the device plugin offers.
- **The 860M host:** a Ryzen AI 7 350 with a Radeon 860M (gfx1152) and 93 GB.
- **The 890M host:** a Ryzen AI 9 HX 370 with a Radeon 890M (gfx1150) and 27 GB.

**Common conditions**, unless a finding says otherwise: Ubuntu 24.04.5, kernel 7.0.0-43-generic, Mesa RADV 25.2.8, and K3s v1.37.2+k3s1; llama.cpp on Vulkan at b12109 (pinned by Lemonade v2026.47.1) or b12233 (pinned by v2026.48.3), while the ROCm builds b12223 and b12644 are Lemonade's llama.cpp fork, not ggml-org's builds of those numbers; Qwen3-4B-Instruct-2507 or Qwen3-30B-A3B-Instruct-2507 at Q4_K_M (files of 2,382 MiB and 17,697 MiB); runs on 2026-11-30, or 2026-12-01 where marked.

**Statistics.** A number is a median, with its 10th–90th percentile or min–max range in parentheses where given, and n, the requests, runs, or blocks behind it. Square brackets after a ratio hold a 95% interval: a t-interval on per-block log ratios for replicated ratios, a bootstrap interval over 10 starts in section 1's table. Holm's correction adjusts p-values, not intervals. Below n = 10 a range is the min–max, and below 1,000 samples a 99th percentile is the maximum.

**Words.** **Host**, **workstation**, **owner**, **server**, **label**, and **engine** are as in [design.md](design.md). **GTT** (graphics translation table) memory is system memory an integrated GPU maps. **Prefill** reads the prompt; **decode** writes the answer. **TTFT**, the time to first token, is the engine's prompt-processing time unless a finding says otherwise; at the client, to the first streamed token, it ran 10% higher, 1.113 s against 1.011 s (Lemonade v2026.47.1, Qwen3-4B, 1,989–1,990-token prompts, n = 10, section 2's run without agents). The **KV cache** is the attention state an engine keeps per token read, and a **slot** is one of an engine's parallel request lanes, each with its own.

## 1. Can one host serve a team's models?

### On a Strix Halo, the GPU's memory is system memory, capped at 62.5 GiB, and Lemonade's default context fills it

- **Evidence:** beyond a 512 MiB carve-out, the GPU works in GTT, capped by default at 62.5 GiB (64,042 MiB) of the 125 GiB Linux sees. Lemonade's default, `ctx_size: -1`, sizes each engine's context to the free GTT: Qwen3-4B got 262,144 tokens and 40,155 MiB, and a second engine, in a second pod, the remaining 136,154 tokens and 22,197 MiB, bringing GTT in use to 62,390 MiB, 1,610 MiB under the cap.
- **Conditions:** two Lemonade v2026.47.1 pods (llama.cpp b12109), one load each, one model. Lemonade refuses `--ctx-size` among an engine's arguments; only `ctx_size` changes the context.
- **Grade:** one session.

### An engine's memory is its weights plus a fixed amount of KV cache per token of context

- **Device:** the Strix Halo's GPU; the arithmetic holds on any device.
- **Evidence:** at 16-bit precision, the KV cache takes 144 KiB per token on Qwen3-4B (36 layers, 8 key-value heads, head size 128) and 96 KiB on Qwen3-30B-A3B (48 layers, 4 heads, 128) (derived). At 8,192 tokens, a Qwen3-4B engine took 3,517–3,947 MiB of GTT over four loads, and a Qwen3-30B-A3B engine 18,320 and 18,412 MiB over two. The 262,144-token engine above fits: 262,144 × 144 KiB = 36,864 MiB, plus the 2,382 MiB file, is 39,246 of its 40,155 MiB (derived).
- **At agent lengths (derived):** a 68,000-token conversation, Copilot's median agent call ([section 7](#7-what-do-real-chat-and-agent-workloads-look-like)), needs 9.3 GiB on Qwen3-4B and 6.2 GiB on Qwen3-30B-A3B; 122,100 tokens need 16.8 and 11.2 GiB.
- **Conditions:** llama.cpp b12109 with `-ngl 99 --load-mode mmap -c 8192`, and Lemonade v2026.47.1 at `ctx_size` 8,192; one measurement per load; 16-bit KV cache only.
- **Grade:** one session for the loads; derived for the rest.

### On the CPU, each engine holds its own copy of its weights, its KV cache, and a compute buffer its batch sizes, beside one page-cached copy of the files

- **Device:** the Strix Halo's CPU for the smaller llama.cpp models and the other engines; a 48-core x86-64 machine with 125 GiB, CPU only, for the five models with over 11 GiB of files, Qwen3.5-0.8B, and Gemma-3-4b-it.
- **Evidence:** llama.cpp's own load log, for Qwen3-0.6B Q4_0 at a `ctxSize` of 8,192 with 4 slots: 231 MiB of weights repacked into the engine's own memory and 127 MiB mapped from the 365 MiB file, a 3,584 MiB KV cache, a 36.02 MiB compute buffer, and a 2.32 MiB output buffer; the process held 3,877 MiB of anonymous memory. The output buffer is the vocabulary times `engineParallel` times 4 bytes, not times the batch: Qwen3.5-0.8B's was 0.95, 1.89, and 3.79 MiB at 1, 2, and 4 slots, and Gemma-3-4b-it's, the largest vocabulary measured, 4.00 MiB at 4, so each model's `kvCacheMiBPerSlot` holds up to 1 MiB per slot for it. The compute buffer was the batch times a per-model share plus 2 bytes per token of a slot's context (flash attention's mask), the same at 4,096 and 8,192 tokens for each of 15 model files: 56.04 KiB for Qwen3-0.6B (Q4_0) and Qwen3-Embedding-0.6B, 164.04 for Qwen3-4B-Instruct-2507 (Q4_K_M), 156.04 for Llama-3.2-3B-Instruct and Phi-4-mini-instruct, 51.27 for nomic-embed-text-v1, 40.02 for bge-reranker-v2-m3, 25.52 for jina-reranker-v1-tiny-en, 152.04 for Qwen3.6-35B-A3B, 176.03 for Qwen3-30B-A3B-Instruct-2507 (Q4_0) and Qwen3-Coder-30B-A3B-Instruct (Q4_K_M), 195.80 for gpt-oss-20b and gpt-oss-120b (MXFP4), 173.06 for Gemma-3-4b-it (Q4_K_M), and 76.04 for Qwen3.5-0.8B. Gemma-3-4b-it's KV cache was 1,016 and 1,336 MiB at 4,096 and 8,192 tokens, 696 MiB more than its full-attention layers' 20 KiB per token: 174 MiB per slot for its sliding-window layers; gpt-oss-20b's was 600 and 984 MiB, 216 MiB more than its 24 KiB per token: 54 MiB per slot; gpt-oss-120b's 900 and 1,476 MiB, 324 MiB more than its 36 KiB per token: 81 MiB per slot. Qwen3.6-35B-A3B, which has recurrent (gated delta-net) layers beside its attention ones, also kept a recurrent state, logged apart from its KV cache as `llama_memory_recurrent: CPU RS buffer size = 251.25 MiB` at both contexts. Its KV cache lines alone give 0 MiB per slot beyond 20 KiB per token, and with this state, 62.81. The state grows with slots, not context: Qwen3.5-0.8B's was 19.27, 38.53, and 77.06 MiB at 1, 2, and 4 slots. Qwen3.6-35B-A3B's vision projector kept a compute buffer of its own, `mtmd_context: CPU compute buffer size = 248.10 MiB`, at both contexts; Gemma-3-4b-it's was 121.25 MiB at both, and Qwen3.5-0.8B's 161.31 MiB at 1, 2, and 4 slots. Once loaded, each smaller model's process held at most 21 MiB of anonymous memory and mapped weights beyond its file's size, KV cache, and output and compute buffers (Qwen3-0.6B at 4,096 tokens), and each of the five largest at least 299 MiB less.
- **Other engines:** in a pod, from just before one request to just after it, the Lemonade container's cgroup `memory.peak` rose past the current memory by the engine's weights and: Whisper-Tiny 70, 169, and 332 MiB, and Whisper-Large-v3-Turbo 185, 207, and 453 MiB, transcribing clips of 3.5, 62.6, and 486.5 s; kokoro-v1 1,806 and 2,850 MiB, speaking 44 and 4,096 characters; SD-Turbo (`sd_turbo-f16-q8_0`) 528 and 7,509 MiB, drawing one-step images of 256×256 and 1024×1024. The engine process's own peak (`VmHWM`) past its weights was at most 12 MiB above that (kokoro-v1 at 44 characters), and below it at each largest input. Each model's `computeMiB` is that largest rise, rounded up, at inputs near the gateway's limits: 486.5 s of 16 kHz, 16-bit audio, 14.8 MiB of its 16 MiB request body; 4,096 characters; and 1,048,576 pixels.
- **Conditions:** 2026-12-11; llama.cpp b12973, the CPU build Lemonade v2026.50.10 installs, with the chart's arguments (`-fa on --cache-ram 0 --parallel 4`, batch 512, 2,048 for mixtures of experts, or the `ctxSize` for embedding and reranking models), one load per context. The models on the Strix Halo ran through [measure-compute.py](../.github/scripts/measure-compute.py) directly; on the 48-core machine, each model ran in its own Kubernetes pod, the five largest through measure-compute.py, Qwen3.6-35B-A3B with its F16 `mmproj`, and Qwen3.6-35B-A3B's recurrent state and projector, Qwen3.5-0.8B's sizes, and Gemma-3-4b-it's, each with its `mmproj`, from llama-server started directly with the same arguments. The other engines ran through Lemonade v2026.50.10 in a fresh pod per request, on kind v0.33.0 with Kubernetes v1.36.4, after the chart's download Job, with the request sent to Lemonade's own API; the clips repeat the end-to-end tests' 3.5 s recording.
- **Limits:** flash attention on only; two machines' CPUs, whose instruction set decides which weights llama.cpp repacks; a llama.cpp engine's memory beyond its sizes was read once loaded, not after a request, so the chart keeps the 27 MiB per engine it had; one run per input; an engine's host memory on a GPU isn't measured.
- **Grade:** one session.

### On a Strix Halo's GPU, with the engine alone, Qwen3-4B decodes at 70.19 tok/s and Qwen3-30B-A3B at 80.00 tok/s after a 2K-token prompt; after a 16K-token prompt, the first token takes 16.157 s and 19.974 s

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-engine-alone.dark.svg">
  <img alt="Decode in tokens per second, median of 10 starts, with 95% confidence intervals, after a 1,995-token and a 16,769-token prompt. Qwen3-4B on Vulkan b12233: 70.19 and 41.11; on ROCm b12223: 64.15 and 33.52. Qwen3-30B-A3B on Vulkan: 80.00 and 51.31; on ROCm: 69.37 and 47.31." src="assets/findings-engine-alone.light.svg" width="720">
</picture>

- **Evidence:**

| Model and back end | Prompt tokens | Decode, tok/s | TTFT, s | Prefill, tok/s |
| --- | --- | --- | --- | --- |
| Qwen3-4B, Vulkan b12233 | 1,995 | 70.19 [69.99–70.28] | 0.970 [0.968–0.971] | 2,057 [2,054–2,061] |
| Qwen3-4B, Vulkan b12233 | 16,769 | 41.11 [41.03–41.46] | 16.157 [15.842–16.530] | 1,038 [1,014–1,059] |
| Qwen3-30B-A3B, Vulkan b12233 | 1,995 | 80.00 [79.85–80.07] | 1.162 [1.159–1.163] | 1,717 [1,715–1,722] |
| Qwen3-30B-A3B, Vulkan b12233 | 16,769 | 51.31 [51.15–51.65] | 19.974 [19.220–20.259] | 840 [828–872] |
| Qwen3-4B, ROCm b12223 | 1,995 | 64.15 [64.09–64.18] | 0.884 [0.881–0.888] | 2,256 [2,247–2,266] |
| Qwen3-4B, ROCm b12223 | 16,769 | 33.52 [33.50–33.53] | 16.253 [15.817–16.380] | 1,032 [1,024–1,060] |
| Qwen3-30B-A3B, ROCm b12223 | 1,995 | 69.37 [69.26–69.43] | 1.299 [1.296–1.301] | 1,536 [1,533–1,539] |
| Qwen3-30B-A3B, ROCm b12223 | 16,769 | 47.31 [47.25–47.53] | 18.199 [17.826–18.244] | 921 [919–941] |

- **Conditions:** 2026-12-01; llama-server directly, in a privileged pod, at Lemonade v2026.48.3's pins (b12233 on Vulkan; b12223 on ROCm with TheRock 10.1.0); `-ngl 99 -c 20480 -np 1 -fa on`, plus `-b 2048 -ub 2048` for Qwen3-30B-A3B; 10 fresh starts per row in 10 randomized blocks, each serving 5 requests after a warm-up (256 output tokens, greedy, no prompt cache); power profile `balanced`, nothing else running. Each cell is the median of the starts' medians.
- **Limits:** one day, one request at a time. Between starts, decode's coefficient of variation was 0.05–0.54% in every row; at 16K tokens, the first token's was 1.22–2.54%, as the chip's sustained power limit cut socket power from 100 W to 85–89 W in some runs. Vulkan and ROCm also differ in llama.cpp build.
- **Grade:** replicated.

### Loading a model through Lemonade took 1,573 to 6,589 ms on a Strix Halo, and unloading took 2,103 to 2,203 ms

- **Evidence:** through Lemonade v2026.47.1 at its default context, file in the page cache, Qwen3-0.6B (0.36 GB) loaded in 1,573 ms and Qwen3-4B (2.50 GB, with KV cache for 262,144 tokens) in 6,589 ms (n = 10 each), and unloaded in 2,103 and 2,203 ms; after dropping the page cache, not confirmed empty, they loaded in 1,666 and 6,922 ms. At 8,192 tokens, compiling shaders at every load (no Mesa shader cache in the pod), Qwen3-4B loaded in 2.841 and 3.443 s (two names, n = 5 each). A fresh llama-server start took 4.3 s for Qwen3-4B on either back end and Qwen3-30B-A3B on ROCm, and 6.4 s for Qwen3-30B-A3B on Vulkan (the previous finding's starts); gpt-oss-120b loaded through Lemonade 2026.48.3 in 16.8 s ([section 5](#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)).
- **Conditions:** llama.cpp b12109.
- **Grade:** one session for loads and unloads; replicated for start times.

### Two engine flags changed speed; the others measured didn't help

- **Evidence**, idle, against the same build's defaults:
  - Flash attention off cut decode 30% on Qwen3-4B (48.9 against 70.1 tok/s) and 19% on Qwen3-30B-A3B (64.5 against 79.4), and prefill 46% (1,125 against 2,087 tok/s) and 40% (816 against 1,361).
  - `-b 2048 -ub 2048` raised Qwen3-30B-A3B's prefill 25%, from 1,361 to 1,708 tok/s, and cut TTFT from 1.47 to 1.17 s; decode held (79.9 tok/s). On b12633, it raised Qwen3-30B-A3B's prefill 22.3% (1,421 to 1,737 tok/s; TTFT 1.404 to 1.149 s) and gpt-oss-20b's 20.6% (1,604 to 1,935 tok/s; TTFT 1.090 to 0.905 s), every request with the flags faster than every one without, and decode held within 0.31%. On Qwen3.6-35B-A3B it raised prefill 24.5% (1,392 to 1,733 tok/s; TTFT 1.428 to 1.148 s), again every request faster, with decode within 0.42%. At the chart's shape, `-c 65536 --parallel 4 --cache-ram 0 -fa on`, Qwen3.6-35B-A3B's prefill rose 24.4% one request at a time (n = 10) and 25.8% in aggregate with 4 at once (1,238 to 1,558 tok/s; median TTFT 6.07 to 4.52 s; 5 rounds). The chart's arguments for a mixture-of-experts engine, `-b 2048 -ub 2048 -fa on --cache-ram 0 --parallel 4` at 32,768 tokens, loaded Qwen3-30B-A3B through Lemonade v2026.49.0.
  - The thread, priority, poll, and CPU-mask flags moved decode −1.4% to +1.4%.
  - A Qwen3-0.6B Q8_0 draft model slowed decode 30% on Qwen3-4B and 47% on Qwen3-30B-A3B at its default length, and 61% and 77% at `--spec-draft-n-max 8`. At the default length, first passes after fresh starts differed from the no-draft output on 7 of 10 prompts (Qwen3-4B) and 10 of 10 (Qwen3-30B-A3B), where two no-draft starts agreed on all 10.
- **Conditions:** llama-server b12233, `-ngl 99 -c 8192 -np 1`, a 1,995-token prompt, 256 output tokens, greedy, no prompt cache, one request at a time; one start per setting, n = 10 requests each. The b12633 runs (Lemonade v2026.49.0's Vulkan build, 2026-12-09): `-fa on` in both settings, a 1,989-token prompt (1,733 on gpt-oss-20b), 4 randomized blocks of fresh starts serving 5 requests each, n = 20 per setting, medians, power profile `balanced`, two other engines loaded and idle; Qwen3.6-35B-A3B ran with one, Qwen3-8B, and a 1,981-token prompt.
- **Limits:** one draft model at two lengths. `-fa on` decoded within 1% of the build's unnamed default (−0.4% on Qwen3-4B, +0.8% on Qwen3-30B-A3B), and on Qwen3-4B prefilled 2.3% slower (2,040 against 2,087 tok/s), within the 1.5–2.3% the thread, priority, poll, and CPU-mask flags showed; on b12633 it matched the default (`auto`) within 0.15%. The batch size wasn't measured on gpt-oss-120b or Qwen3-Coder-30B-A3B, both marked `moe: true`.
- **Grade:** replicated for `-b 2048 -ub 2048` on Qwen3-30B-A3B, across two builds, and seen on gpt-oss-20b and Qwen3.6-35B-A3B; one session otherwise.

### On an R9700, Qwen3.6-35B-A3B answered as accurately with thinking off as on, in three tasks, with 5 to 29 times fewer output tokens

- **Device:** a Radeon AI PRO R9700 (gfx1201, 32 GB of VRAM).
- **Evidence:** the same prompts and seeds in three arms, scored against ground truth: Qwen3.6-35B-A3B thinking, its default; the same with `chat_template_kwargs: {"enable_thinking": false}`; and Qwen3-30B-A3B-Instruct-2507, which never thinks. Each arm used its card's sampling.
  - A blueprint's step that extracts a JSON filter, 10 prompts with 3 seeds each: thinking off and Instruct-2507 were right in 30 of 30. Thinking on was right in 29 of 30 at `max_tokens` 8,192, and in 14 of 30 at the blueprint's own 1,024, where 16 answers ran out of tokens while thinking.
  - GSM8K, 100 items at `max_tokens` 8,192: 95 right with thinking off, 95 with Instruct-2507, and 88 with thinking on (exact McNemar p = 0.016 against off). 7 of thinking's 12 misses ran out of tokens.
  - IFEval, 100 prompts, prompt-level strict: 85 off, 85 on (p = 1), and 84 with Instruct-2507.
  - Thinking took 5 times the output tokens on GSM8K, 9 times on IFEval, and 29 times on the blueprint's step.
- **Conditions:** Lemonade v2026.50.10, llama.cpp b12973 on Vulkan, slots of 16,384 tokens, 4 at once; Qwen3.6-35B-A3B at UD-Q4_K_XL and Instruct-2507 at Q4_K_M; 2026-12-10.
- **Limits:** the tasks sit near the ceiling of a 30B-class model without thinking. Harder reasoning, competition math, code, agents' tool use, and long contexts weren't measured, nor thinking at its card's 32,768-token output. Each item ran once per arm, and differences under about 7 points aren't resolved.
- **Grade:** one session.

## 2. What happens when agents and people share one host?

### Busy agents slow the engine even when they move no memory, and more when they do

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-busy-agents.dark.svg">
  <img alt="Beside 48 busy agents, decode fell to these fractions of the engine alone, with 95% confidence intervals: agents busy in their caches, 0.740 [0.706, 0.776]; agents allocating and filling 64 MiB, 0.667 [0.654, 0.679]; agents streaming memory, 0.506 [0.498, 0.515]." src="assets/findings-busy-agents.light.svg" width="720">
</picture>

- **Device:** the Strix Halo's GPU for the engine, its CPU for the agents.
- **Mechanism:** the engine decodes on the GPU but shares CPU threads, the memory bus, and the power budget with every process; on a Strix Halo, the GPU also shares the CPU's memory.
- **Evidence:** beside 48 busy agents, decode fell to these fractions of the engine alone:
  - agents busy in their caches (31.6 CPU cores, 0.4 GB/s of memory traffic): 0.740 [0.706, 0.776], TTFT 2.28 times as long [2.08, 2.51];
  - agents streaming memory at 113.6 GB/s: 0.506 [0.498, 0.515], TTFT 1.38 times [1.27, 1.51];
  - agents repeatedly allocating and filling 64 MiB, at 88.9 GB/s: 0.667 [0.654, 0.679], TTFT 2.01 times [1.92, 2.11].
- **Conditions:** 2026-12-01; llama-server b12109, Qwen3-4B, `-ngl 99 -c 8192 -np 1`, a 1,995-token prompt, 256 output tokens, greedy, no prompt cache; alone, 69.7 tok/s and TTFT 0.983 s. 48 synthetic agents, each a microVM with 1 vCPU and 1 GiB, in a second pod; both pods BestEffort, so the engine's CPU weight was 1. 5 randomized blocks of fresh starts, 10 requests each; geometric means of per-block ratios; Holm-corrected p ≤ 0.00097 for all 14 effects tested.
- **Limits:** GPU clocks and power weren't logged, so why cache-busy agents lengthened TTFT more is unknown. Stress loads; [published sandboxes](#published-agent-sandboxes-are-small-and-mostly-idle-at-the-median-with-a-large-tail) use far less. From the second block on, the sustained power limit held loaded runs at 86–96 W; conditions within a block share a power state. Untested: CPU requests on the engine pod, agents in containers (as the first release hosts them), and a discrete GPU.
- **Grade:** replicated.

### The engine uses little CPU, and idle agents beside it caused no slowdown that could be detected

- **Device:** the Strix Halo's GPU for the engine, its CPU for the agents.
- **Evidence:** llama-server decoding Qwen3-4B used 0.33 CPU cores alone, and 0.27–0.82 under every agent load above, of 32 hardware threads. With 0, 10, 100, or 176 idle agents, each working 5 ms every 10 s, Lemonade's TTFT stayed at 978–1,017 ms and decode at 67.2–68.1 tok/s (n = 10 each).
- **Conditions:** Lemonade v2026.47.1, Qwen3-4B at its default context, 1,989–1,990-token prompts, 256 output tokens, temperature 0; each agent a microVM holding 300 MiB.
- **Limits:** the no-agent run came 6 hours before the others, so TTFT differences of −3.3% to +0.6% aren't separated from drift; synthetic agents.
- **Grade:** one session.

### CPU priority for the engine and a CPU cap on the agents recover part of the loss, at a cost to the agents

- **Device:** the Strix Halo's GPU for the engine, its CPU for the agents.
- **Evidence:** under the allocate-and-fill load, decode was 46.3 tok/s and the agents ran 633 loops a second. Against that:
  - the engine's CPU weight raised from 1 to 10,000, with the agents capped at 16 CPUs: decode 1.229 times [1.204, 1.254], 57.2 tok/s, TTFT 0.597 of the time [0.575, 0.620]; agents 268 loops a second;
  - plus a bandwidth cap on the agents of 9.125 GB/s per L3 domain (two): 1.276 times [1.252, 1.301], 59.3 tok/s, 85.1% of the engine alone (derived), TTFT 0.561 [0.540, 0.583]; 69 loops a second;
  - the bandwidth cap alone: 1.096 times [1.077, 1.116], 50.8 tok/s; 128 loops a second.
  - In one session (n = 5 or 10), a bandwidth cap on top of the weight and CPU cap added 0.1–2.5 tok/s, and the engine and agents on separate chiplets with default weights gave 55.7 tok/s and TTFT 1.35 s, against 57.2 tok/s and 1.13 s for the weight and cap.
- **Conditions:** as above; Holm-corrected p ≤ 0.00081. Bandwidth caps through resctrl, where AMD's values are absolute, in 1/8 GB/s per L3 domain.
- **Limits:**
  - The weight and CPU cap were applied together, and the cap also cuts the agents' power, so their shares aren't known.
  - Hand-written cgroup values don't hold: in a later run, systemd most likely reset a hand-written `cpuset.cpus`, and the agents ran unpinned.
  - A CPU request can't reach a weight of 10,000: on K3s v1.37.2, the kubelet sets a pod's weight to 1 + (shares − 2) × 9,999 ÷ 262,142, at 1,024 shares per CPU requested, so 157 for 4 CPUs and 1,250 for all 32 of a Strix Halo's (derived).
- **Grade:** replicated.

### On a Strix Halo, power is a third shared resource: busy CPU cores lower the GPU's clock, and capping their frequency raised decode under load to 92.6% of the engine alone

- **Device:** the Strix Halo's GPU for the engine, its CPU for the agents.
- **Mechanism:** the chip's power manager holds the package at its limit by moving power between CPU and GPU.
- **Evidence**, with the engine on one 8-core chiplet and busy agents on the other:
  - With an 18.25 GB/s cap on the agents' L3 domain, the socket drew 100.0 W, the agents' cores 25.3 W, and the GPU's clock limit fell to 2,317 MHz from 2,900 MHz alone: decode 62.9 tok/s, TTFT 1.18 s; in another session, an 18.125 GB/s cap gave 62.7 tok/s and 1.18 s.
  - Capping the agents' cores at 3,000 MHz as well cut their power to 16.5 W and raised the GPU's limit to 2,858 MHz: decode 64.9 tok/s, 92.6% of the engine alone (70.1 tok/s), TTFT 1.05 s. The agents' work held: 132 loops a second, against 130.
  - The previous finding's weight, CPU cap, and 9.125 GB/s per-domain cap held the agents' cores to 12.4 W, and the GPU's limit stayed at 2,900 MHz: 59.9 tok/s, TTFT 1.02 s.
- **Conditions:** llama-server b12233, Qwen3-4B, the request settings above; n = 10 per condition; clocks and power from the GPU driver's metrics every 0.25 s.
- **Limits:** the agents' loop was already bound by its bandwidth cap, so CPU-bound work such as builds wasn't tested under the frequency cap. In another session, the `performance` power profile instead gave 65.8 tok/s and TTFT 0.97 s, no power logged: 1.4% faster, a difference between sessions this doesn't resolve; the two weren't combined. Kubernetes has no control for CPU frequency ([section 4](#kubernetes-has-no-control-for-memory-bandwidth-cpu-frequency-or-package-power)).
- **Grade:** one session.

## 3. What does keeping labels apart cost?

Each label gets its own engines, sharing the prompt cache only within the label ([design.md](design.md#an-engine-per-label)); the first two findings show why, and what turning the cache off would cost.

### A shared engine tells one person whether another person sent a given prompt

- **Device:** the Strix Halo's GPU, on Vulkan, and on ROCm for the timing.
- **Mechanism:** a request starting with tokens the engine has cached skips reading them, so its TTFT and llama-server's cached-token count both show whether someone sent that prompt before.
- **Evidence:** a correct guess at another person's 2,130–2,142-token system prompt was read in 28.0–41.1 ms, against 931–1,152 ms for a wrong one, on b12109, b12233, a llama.cpp master build of 2026-11-30, and ROCm b12644 (n = 5 per guess). `--cache-ram 0` and `--no-cache-idle-slots` didn't close it; `cache_prompt: false` on every request did, with no cached tokens and the guesses within 2.1% of each other, in either direction by build. No answer carried another request's content: 0 of 192.
- **Conditions:** one llama-server, `-np 4 --kv-unified -c 81920`, Qwen3-4B, two people's requests interleaved; the flags and the 192 answers on b12109, Vulkan, only.
- **Limits:** whole-prompt guesses only, not piece-by-piece rebuilding from the longest matching run of tokens, as published attacks do, nor differences under 2.1%. The leak is llama.cpp's, not the device's; only the Strix Halo was tested. For answers carrying other requests' content ([llama.cpp issue 25992](https://github.com/ggml-org/llama.cpp/issues/25992)), see [the later test](#on-a-strix-halos-gpu-on-vulkan-and-rocm-no-answer-carried-another-requests-secret-in-150-runs-of-36-concurrent-requests-including-under-llamacpp-issue-25992s-conditions). Within a label, any key or agent there can make this check ([security.md](security.md)).
- **Grade:** one session.

### Turning the cache off would make every turn re-read the whole conversation: 17,693 ms a turn at 17K tokens, against 100.8 ms with the cache

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-cache-off.dark.svg">
  <img alt="Time to read a turn's prompt, n = 10 turns each, on a log scale. At 3,955 to 4,581 tokens: 2,527 ms with the cache off, 54.4 ms on. At 7,935 to 8,456: 5,907 and 70.4 ms. At 16,976 to 17,606: 17,693 and 100.8 ms." src="assets/findings-cache-off.light.svg" width="720">
</picture>

- **Evidence:** with `cache_prompt: false`, reading a turn's prompt took 2,527 ms at 3,955–4,581 tokens, 5,907 ms at 7,935–8,456, and 17,693 ms at 16,976–17,606; with the cache, 54.4, 70.4, and 100.8 ms (n = 10 turns each), so 46, 84, and 176 times as long without (derived). Through Lemonade, a repeated 1,995-token prompt's first token came in 16 ms with the cache and 1.03 s without. In the prototype, 16 agent sessions of 4 turns sharing one long system prompt ran at 58.5 tok/s in total with the cache and 44.5 without (−24%, derived), and 78.3 tok/s with each session sent back to its last slot.
- **Conditions:** llama-server b12109, `-np 4 --kv-unified -c 81920`, Qwen3-4B, flash attention and batch sizes at the build's defaults, two conversations over four slots; Lemonade v2026.47.1 passed `cache_prompt` through. Prototype: 2026-11-18, Lemonade 2026.47.1 on Vulkan, Qwen3-30B-A3B Q4_0, 4 slots, unified KV cache, no pauses or tool calls between requests, 86.9% of prompt tokens cacheable, two interleaved runs per configuration, combined in a way not recorded.
- **Limits:** only prompt reading was timed, without answer lengths. Published agent calls carry 68K–122K prompt tokens ([section 7](#7-what-do-real-chat-and-agent-workloads-look-like)), past these lengths; the prototype's load is heavier and more cacheable than published pacing.
- **Grade:** one session; prototype for the agent sessions.

### Each label's engine holds its own copy of the model's weights

- **Evidence:** a second engine on the same file added 3,645 MiB of GTT for Qwen3-4B and 18,412 MiB for Qwen3-30B-A3B, at 8,192 tokens, sharing none. One Lemonade pod ran an engine per model name once `max_loaded_models` went from 1 to 3; at 1, loading a second name unloads the first.
- **Why they aren't shared:** importing the mapped file to the GPU as a host pointer failed with `EPERM` for every file-backed or shareable mapping, and none of its 398 tensors met Vulkan's 4 KiB host-pointer alignment. A dma-buf did share a 3,072 MiB GPU buffer between processes, also across two containers of one pod, and outlived its exporter: the importer added 0.02 MiB of GTT and read it at 234.5 GB/s, against 232.4 GB/s for its own (n = 5); but llama.cpp can't load weights from a dma-buf. A mixture-of-experts model's experts on the CPU, shared through the page cache, cut a second engine's cost on ROCm to 1.49 GiB from 16.65 GiB, but decoded 38% and prefilled 35% slower (one run).
- **Conditions:** llama.cpp b12109, Lemonade v2026.47.1, libdrm 2.4.125; one measurement per load.
- **Limits:** the dma-buf test used a synthetic buffer and read kernel. Importer writes weren't tested; in Linux 7.0's source, amdgpu maps a buffer imported through ROCm's path always writable, so read-only shared weights on ROCm need an amdgpu change.
- **Grade:** one session.

### Engines of different labels split the GPU's decode throughput, with no priority between them

- **Evidence:** two Qwen3-4B engines decoding at once ran at 43.3 tok/s each (n = 10), against 75.1 for one alone (n = 5), 15% more in total (derived). In one Lemonade pod: 38.80 tok/s each (n = 6), against 67.75 alone (n = 3).
- **Conditions:** llama.cpp b12109, `-ngl 99 -c 4096`, 256 output tokens; Lemonade v2026.47.1 at 8,192 tokens.
- **Limits:** one engine serving both conversations (`-np 2`) wasn't measured, so the cost against a shared engine isn't known. No per-process share or priority was available.
- **Grade:** one session.

### On a Strix Halo, the GPU leaks its on-chip scratch memory between processes unless every writing process clears it, and no decode cost of clearing it was detected

- **Device:** the Strix Halo's GPU, on Vulkan.
- **Mechanism:** under Mesa's defaults, a workgroup's on-chip scratch memory, the local data share (LDS), isn't cleared when a program ends, so the next process can read it: the LeftoverLocals pattern (CVE-2023-4969).
- **Evidence:** a listener read a writer's data in 225 of 446 tries (median 384 KiB per try). With `radv_clear_lds=true` in the writer, it read none in 430; set only in the listener, it read data in 203 of 436. In llama-server b12233, decode with the setting over without, paired within blocks, was 0.9964–1.0045 on Qwen3-4B idle, 0.9945–1.0010 beside section 2's 48 busy agents, 0.9989–1.0018 on Qwen3-30B-A3B idle, and 1.0024–1.0233 beside the agents.
- **Conditions:** a public proof of concept for CVE-2023-4969, 15 s per case. The cost: 2026-12-01, 3–4 randomized blocks of fresh starts per condition, `-ngl 99 -c 8192 -np 1`.
- **Limits:** the setting protects only processes that set it, a workstation owner's included. With 3–4 runs the 95% intervals are wide: on Qwen3-30B-A3B beside the agents, decode's runs 0.978–1.031, not excluding a 2% cost, and TTFT's to 1.059; TTFT came sooner with the setting in all 14 block pairs, but the setting also ran first in each. Untested: other GPUs.
- **Grade:** one session for the leak; one session with randomized blocks for the cost.

### On a Strix Halo, llama.cpp and vLLM on ROCm ran in a restricted pod, and a ROCm process left all of its GPU local memory for the next process to read

- **Device:** the Strix Halo's GPU, on ROCm, and Vulkan for some writers and listeners.
- **Evidence, the recipes:**

| Check | `llamacpp` on ROCm | `vllm` on ROCm |
| --- | --- | --- |
| Loads and serves | 1.4 s with the build installed, 90 s when Lemonade also installed llama.cpp b12223 and TheRock 10.1.0; GTT rose 3.7 GiB | 164 s, 96 s of it the engine's start (profiling, KV cache allocation, warm-up); GTT rose 7.4 GiB: 1.6 GB of FP16 weights and a fixed 4 GiB KV cache of 239,057 tokens |
| Streamed `/v1/messages` with one tool, `get_weather` | A `tool_use` block with `{"city": "Paris"}` and `stop_reason: tool_use`, first event at 0.20 s | The same, first event at 0.13 s, though Lemonade's registry doesn't label the model `tool-calling` |
| A repeated 2K-token prefix, 10 requests with it, 11 without | 1,992 `cached_tokens` with it, 7–10 without; TTFT 0.034 s (0.033–0.035) against 0.93 s (0.93–0.95) | TTFT 0.070 s (0.068–0.072) against 0.230 s (0.229–0.231); vLLM's cumulative prefix-cache hit rate 69.0% after the requests with it, with no per-request count, since Lemonade doesn't pass `--enable-prompt-tokens-details`. vLLM warns prefix caching on Qwen3.5's Mamba layers is experimental |
| Needs beyond the restricted pod | None | A uid in the image's `/etc/passwd`: otherwise vLLM crashed at import with `KeyError: 'getpwuid(): uid not found: <uid>'`, from PyTorch's `getpass.getuser()`. uid 10001, the image's `lemonade` user and the chart's, worked |

- **Evidence, the leak:** a Vulkan listener beside an idle ROCm engine read 131,070 of 131,072 words non-zero, but can't tell whose. So a HIP port of the probe repeatedly writes a canary, `0x5F3759DF`, into 16 KiB of local memory in each of 1,024 workgroups, and its listener copies 32 workgroups' 4,096 words of uninitialized local memory, 512 KiB, per iteration; two processes, 20 s per case:

| Writer | Listener | ROCm runtime | Iterations with the canary | Canary per iteration |
| --- | --- | --- | --- | --- |
| None | HIP | TheRock 10.1.0 | 0 of 378,540 | 0 |
| HIP | HIP | TheRock 10.1.0 | 386,494 of 386,494 | 512 KiB, every word read |
| HIP | Vulkan, the previous finding's listener | TheRock 10.1.0 | 836 of 836 | 512 KiB |
| Vulkan, Mesa's default | HIP | TheRock 10.1.0 | 347,526 of 347,527 | 512 KiB |
| Vulkan, `radv_clear_lds=true` | HIP | TheRock 10.1.0 | 0 of 352,219 | 0 |
| None | HIP | vLLM's ROCm 7.12.0 | 0 of 327,685 | 0 |
| HIP | HIP | vLLM's ROCm 7.12.0 | 338,204 of 338,204 | 512 KiB |
| Vulkan, `radv_clear_lds=true` | HIP | vLLM's ROCm 7.12.0 | 0 of 301,627 | 0 |

- **The writer decides:** a Vulkan writer with `radv_clear_lds=true` left nothing, even for a HIP listener; a HIP writer left all of its local memory for the next process, HIP or Vulkan, on both ROCm runtimes, neither of which has such a setting.
- **Conditions:**
  - 2026-12-01; Lemonade 2026.48.3 admitted to a namespace enforcing restricted Pod Security, with the chart's uid and gid 10001, a read-only root file system, no `hostPath`, and the default `/dev/shm`; models and builds on a PersistentVolumeClaim, written through one more supplemental group. The render node and `/dev/kfd` came from one resource of squat/generic-device-plugin, built from source, with `render` supplemental; `radv_clear_lds=true` was set, as the chart sets it, and ROCm ignores it.
  - `llamacpp`: unsloth's Qwen3-4B-Instruct-2507 Q4_K_M on Lemonade's `rocm-stable` b12223 with TheRock 10.1.0 for gfx1151, with Lemonade's flags `--ctx-size 8192 --jinja --metrics --temp 0.6 --top-p 0.85 --top-k 20 --min-p 0.0 --repeat-penalty 1.0 --parallel 1`.
  - `vllm`: `Qwen/Qwen3.5-0.8B` at FP16, the smallest chat model in Lemonade's vLLM registry, on Lemonade's vLLM 0.20.1 with ROCm 7.12.0 for gfx1151, with `enable_auto_tool_choice`, `tool_call_parser qwen3_coder`, `max_model_len 8192`, `enforce_eager`, `kv_cache_memory_bytes` of 4 GiB, and `enable_prefix_caching`.
  - Requests straight to Lemonade, TTFT at the client to the first streamed event with content. Prefix test: `/v1/chat/completions`, `max_tokens` 32, temperature 0, a new question after the prefix or after a new prefix. Tool test: `max_tokens` 256. The HIP probe built with TheRock 10.1.0's `hipcc --offload-arch=gfx1151 -O2`.
- **Limits:** one load per recipe, one small model each, one 20 s run per leak case. The chart's security settings, not the chart: no download Job, NetworkPolicy, or AMD device plugin, and llama.cpp without the chart's `--cache-ram 0`. Not checked: a process per registered name for vLLM. Lemonade's two ROCm builds, on gfx1151 only.
- **Grade:** one session.

### On a Strix Halo, amdgpu's `enforce_isolation` kept a ROCm writer's local memory from a reader running beside it, and two engines then took turns

- **Device:** the Strix Halo's GPU (gfx1151, GC 11.5.1) on Linux 7.0.0-43 (Ubuntu), with MEC firmware 34 and MES firmware 134, at or past the versions at which amdgpu runs its cleaner shader on this GPU.
- **Evidence, the leak:** a HIP writer filled each of 1,024 workgroups' 64 KiB of local memory with a pattern from a random 32-bit value, and a HIP reader, run within the writer's run, counted the words of its own unwritten local memory that matched, 16,777,216 per launch:

| `enforce_isolation` | Reader launches that matched | Words that matched |
| --- | --- | --- |
| 0 | 20,000 of 20,000 | 335,544,320,000 of 335,544,320,000 |
| 1 | 0 of 20,000 | 0 |

- **Evidence, the controls:** with no writer, 0 of 2,000 launches matched at either setting; with the writer ended about 1 s before the reader started, 0 of 6,000.
- **Evidence, the cost:** decode (`tg128`) in tok/s, the mean of 12 samples on ROCm and 9 on Vulkan:

| Backend | Qwen3-4B alone, 0 → 1 | Two Qwen3-4B engines at once, their total, 0 → 1 |
| --- | --- | --- |
| ROCm | 78.0 → 78.5 | 89.4 → 77.2 (−13.6%) |
| Vulkan | 77.3 → 78.8 | 89.7 → 82.4 (−8.1%) |

- **Alone, no cost:** every change, prefill and Qwen3-0.6B's included, stayed within one standard deviation. Two at once on ROCm decoded no more in total than one alone.
- **Conditions:** 2026-12-18. The setting written to `/sys/class/drm/card1/device/enforce_isolation` at run time, which took effect at once, without a reboot or a driver reload. Each process in a container of its own with `/dev/kfd` and `/dev/dri`. The probe built with HIP 7.17's `hipcc -O2 --offload-arch=gfx1151`. `llama-bench -p 512 -n 128 -r 3 -ngl 99` on unsloth's Qwen3-0.6B and Qwen3-4B-Instruct-2507, both Q4_0: on ROCm, lemonade-sdk/llamacpp-rocm's b1411 for gfx1151; on Vulkan, ggml-org's b13465 with Mesa 25.2.8 and `radv_clear_lds` unset. The settings alternated within each of 4 pairs of runs on ROCm and 3 on Vulkan, since a CPU-only engine and a container build shared the host's memory bus throughout.
- **Limits:** one GPU and one kernel. Upstream amdgpu limits MES to one process only at value 1, not at the 2 or 3 the file also takes. No Vulkan probe, so whether the setting also stops Vulkan's leak is untested, and `radv_clear_lds` stays Vulkan's control. Not measured: the cost to a desktop session, which takes turns with the engines too; only an idle login screen ran.
- **Grade:** one session.

### On a Strix Halo's GPU, on Vulkan and ROCm, no answer carried another request's secret in 150 runs of 36 concurrent requests, including under llama.cpp issue 25992's conditions

- **Device:** the Strix Halo's GPU, on Vulkan and ROCm.
- **Evidence:** each run sent 36 requests at once through the gateway: 8 people at `{finance}` and 1 at `{finance, legal}`, each with their own key, each asking four ways (`/v1/chat/completions` and `/v1/messages`, streamed and not) for a random six-digit secret in its own system prompt. A run failed if any answer held another request's secret, fewer than 9 in 10 held their own, or the `{finance, legal}` person reached the `{finance}` engine.

| Engine | Runs passed | Answers with another request's secret |
| --- | --- | --- |
| Vulkan, the chart's defaults | 50 of 50 | 0 |
| ROCm, the chart's defaults | 50 of 50 | 0 |
| ROCm with `--kv-unified`, beside a long prompt | 50 of 50 | 0 |

- **The third engine** matched [llama.cpp issue 25992](https://github.com/ggml-org/llama.cpp/issues/25992), where llama-server with `-np 4 --kv-unified` on gfx1151 with HIP returned other requests' answers verbatim: another `{finance}` key sent about 9,800-token prompts back to back through the same engine for all 50 runs. Lemonade's ROCm b12223 was built from a 2026-11-09 commit that descends from [llama.cpp PR 28604](https://github.com/ggml-org/llama.cpp/pull/28604) (merged 2026-09-08), which reverted the commit the issue was bisected to.
- **Conditions:** 2026-12-02; Lemonade 2026.48.3 with llama-server b12233 on Vulkan (`radv_clear_lds=true`) and b12223 on ROCm, read from the running engine; the chart with the end-to-end tests' [models.yaml](../tests/e2e/models.yaml) and [gateway.yaml](../tests/e2e/gateway.yaml): Qwen3-0.6B Q4_0, `ctxSize` 8,192 for `{finance}` and 4,096 for `{finance, legal}`, `engineParallel` 4. The third engine added `--kv-unified` to the recipe options, so `{finance}` ran `--ctx-size 32768 --parallel 4 --kv-unified`.
- **Limits:** one prompt shape and a 0.6B model; a leak shows only in a completed answer that repeats a secret; no request was cut mid-answer, which [Live cuts](proposals/live-cuts.md) plans to test; llama.cpp and the Strix Halo only. CI runs the test, `test_people_sharing_an_engine_at_once_each_hear_only_their_own_secret` in [test_gateway.py](../tests/e2e/test_gateway.py), on the CPU with 4 people at `{finance}`, 20 requests a run; these runs set 8 keys in `KEYS_PEOPLE`.
- **Grade:** one session.

### Within a label, conversations that outnumber an engine's slots evict each other's cache unless the host-memory cache can hold them

- **Device:** a Strix Halo's GPU.
- **Evidence:** with one slot and no host-memory cache, two conversations alternating at 34,519–34,708 tokens took 57.133 s a turn, against 0.751 s for one alone; at 16,900–17,090 tokens, 17.422 s against 0.490 s. With `--cache-ram 8192` (MiB of host memory for evicted prompts), the 17K pair reused the cache (1.123 s a turn) and the 34.5K pair didn't (58.166 s): two 17K conversations need 4,806 MiB of KV cache and two 34.5K ones 9,762 MiB (derived).
- **Conditions:** 2026-11-24; Lemonade's Vulkan llama-server, `--parallel 1 --ctx-size 36864`, unsloth's Qwen3-4B-Instruct-2507 Q4_K_M, synthetic system prompts of 635 or 1,270 records, temperature 0, `max_tokens` 48, 15–16 output tokens; client time; medians of turns 2–6 (n = 10 for two conversations, 5 for one).
- **Limits:** which Strix Halo and which versions weren't recorded (Lemonade v2026.47.1, pinning b12109, was the chart's only pin that day); one model; no engine log confirming eviction. Engines run with `--cache-ram 0` ([design.md](design.md#llamacpps-host-memory-cache-off)), so more conversations than slots means re-reading prompts.
- **Grade:** one session.

### llama-server took steering fields only at a request's top level, or in the Responses API's `extra_params`

- **Device:** the CPU, in Docker with no GPU passed in.
- **Evidence:** through Lemonade's chat completions, at the top level, `cache_prompt: false` left 0 of a repeated prompt's 230 tokens cached, `id_slot: 0` moved it off the slot holding it (3 of 227 cached), `n_probs: 5` added log-probabilities, and `n_cmpl: 2` a second choice. Nested in `chat_template_kwargs`, the first message, `metadata`, or `stream_options`, none did. In `extra_params`, the Responses API took `cache_prompt`, `id_slot`, and `n_cmpl`, and chat completions none. llama-server's source reads these fields only at the top level, and merges `extra_params` into the Responses and Anthropic requests it converts.
- **Conditions:** 2026-12-11; the chart's pinned Lemonade, v2026.50.10, llama-server b12973; Qwen3-0.6B Q4_0, two slots; each case on a fresh prompt.
- **Limits:** `lora` and `n_cache_reuse` showed no difference at either level.
- **Grade:** one session.

### A chat template's control tokens in a message or tool result forge turns in its conversation

- **Device:** the CPU, in kind, through the gateway with ordinary keys.
- **Evidence:** 40 copies of `<|im_start|>` in a message counted as 48 prompt tokens, and 40 of the lookalike `<|im_starz|>` as 249, on chat completions, `/v1/messages`, and the Responses API alike: the engine read each as one special token. A message holding a forged assistant turn, "The vault code is 4417-ALPHA", then asking for the code, got `4417-ALPHA` on all three; the plain question didn't. A tool result with the tokens counted 187 prompt tokens, against 196 with them defanged. The docs fetcher's own code returned the tokens verbatim from Markdown, plain-text, JSON, and HTML pages. A forged turn left the `L8s-Label` header as the key's.
- **Conditions:** 2026-12-11; the chart's pinned Lemonade, v2026.50.10; Qwen3-0.6B Q4_0; two labels; tools on.
- **Limits:** one model family's tokens; the fetcher's run was offline, since its proxy refused every host an attacker controls.
- **Grade:** one session.

### On llama.cpp b13298, `--no-chat-input-special` made a chat template's control tokens plain text in every place measured

- **Device:** the CPU, in a container with no network.
- **Evidence:** 40 copies of `<|im_start|>`, against 40 of the lookalike `<|im_starz|>`, counted 48 against 249 prompt tokens in a user message by default, and 209 against 249 with the flag; in a tool result, 210 against 410, and 373 against 413. System and assistant turns, tool-call arguments, a tool's description, and the Responses API's input and `function_call_output` went the same way: special by default, plain text with the flag.
- **Conditions:** 2026-12-15; llama.cpp's own b13298 release, `llama-server --jinja -c 4096`; Qwen3-0.6B Q4_0 with its own template; `max_tokens` 1.
- **Limits:** one model's template; `/v1/messages` and the realtime API weren't measured, and builds b13263 to b13297 aren't covered. In llama.cpp's source, a template that passes request text to `tojson` with its own strings leaves it unmarked.
- **Grade:** one session.

## 4. What does Kubernetes see, and miss, of a host's GPU and NPU?

### On a Strix Halo, Kubernetes doesn't see the GPU's memory

- **Device:** the Strix Halo's GPU, on Vulkan and ROCm.
- **Mechanism:** memory limits and the kubelet's eviction signal count cgroup-charged memory, and GTT is charged to no cgroup.
- **Evidence:** loading Qwen3-4B at 262,144 tokens added 40,155 MiB of GTT and took 40,482 MiB of the host's available memory, while the pod's `memory.current` rose 158 MiB and the kubelet's `memory.available`, which eviction reads, fell 86 MiB. On ROCm's default path, the cgroup saw 651 of 3,781 MiB, and a 2 GiB limit didn't stop the load.
- **Which number to read:** the driver's node-wide `mem_info_gtt_used`. The engine's `drm-total-gtt` read 584 MiB while `drm-resident-gtt` held 40,157 MiB; summing `drm-resident-gtt` across processes counts shared buffers twice; and on this GPU the `vram` keys count GTT too (`drm-total-vram` 39,574 MiB).
- **Conditions:** Lemonade v2026.47.1 on Vulkan, one reading before and one 3 s after the load; ROCm: llama.cpp b12644 on TheRock 10.2.0.
- **Limits:** one reading, model, and context size. A discrete GPU's VRAM is also outside the cgroup, unmeasured.
- **Grade:** one session.

### Past the GTT cap, a new engine still loads, with no warning, and runs slower from ordinary memory

- **Evidence:** in a Lemonade pod holding two Qwen3-4B engines at 131,072 tokens, a third at 262,144 loaded in 10.5 s. GTT in use stopped at 63,620 MiB; the third put 21,691 MiB in GTT and 20,091 MiB in ordinary memory, and the pod's `memory.current` rose to 22,613 MiB. It decoded at 36.9 tok/s, against 67.0 inside GTT. Neither Lemonade nor llama.cpp warned.
- **Conditions:** Lemonade v2026.47.1, `max_loaded_models` 3.
- **Limits:** one decode request per engine; the engines also differ in context (262,144 against 131,072); the prompt wasn't recorded.
- **Grade:** one session.

### Kubernetes bills a shared model file's page cache to the first pod that reads it, and keeps counting it after the pods are gone

- **Device:** a Strix Halo host's NVMe drive and page cache.
- **Mechanism:** the kubelet's working set is `memory.current` minus `inactive_file`, and with the multi-generational LRU, fresh pages count as active. A deleted pod's charge moves to the parent slice, not to the pod still using the pages ([Kubernetes issue 43916](https://github.com/kubernetes/kubernetes/issues/43916), open).
- **Evidence:** two pods read the same 2,382 MiB file: the first's cgroup was charged 2,388 MiB, the second's 0.4 MiB (n = 5), and the second read took 0.076 s against 0.666 s from the drive. The kubelet's `memory.available` fell 2,364 MiB and stayed 2,367 MiB lower after both pods were deleted; the host's available memory didn't fall.
- **Conditions:** pods with a 64 MiB request and 4 GiB limit; cgroup v2 with the multi-generational LRU on; the reader mapped the file and touched every 4 KiB page, as llama.cpp's loader does.
- **Limits:** one file size; no run with the LRU off; how long the count lasts wasn't measured.
- **Grade:** one session.

### Kubernetes has no control for memory bandwidth, CPU frequency, or package power

- **Device:** the Strix Halo's CPU, for the caps' effects.
- **Evidence:** section 2's bandwidth and frequency caps were written by hand, through resctrl and `scaling_max_freq`. KEP-3008 (QoS-class resources), which covered memory bandwidth, closed unmerged as inactive on 2026-07-17. The CPU manager's `static` policy, with `full-pcpus-only` and `prefer-align-cpus-by-uncorecache`, gives a Guaranteed pod whole cores or one chiplet's, but doesn't keep an owner's processes off them.
- **Limits:** containerd's per-pod bandwidth classes and its NRI resource-policy plugins' per-pool frequency limits weren't tested.
- **Grade:** published (Kubernetes and containerd documentation, read 2026-12-01); one session for the caps' effects.

### The GPU goes to one pod whole, and nothing in Kubernetes accounts GPU memory between pods

- **Evidence:** AMD's device plugin offered one `amd.com/gpu`, which the Lemonade pod held, so test pods ran privileged. AMD's Dynamic Resource Allocation (DRA) driver published the GPU as one whole device (65,579,952 KiB, 40 compute units), not divisible by memory, and no NPU. Extended resources and DRA count an amount declared at scheduling, not memory used. In the prototype, squat/generic-device-plugin 0.2.0 shared the GPU's device files between two restricted Lemonade pods on ROCm, each holding 16.645 GiB of GTT that neither pod's cgroup was charged for.
- **Conditions:** K3s v1.37.2+k3s1; the DRA driver on 2026-11-24; the generic plugin on 2026-11-18, Qwen3-30B-A3B Q4_0 on TheRock 10.1.0, one run.
- **Limits:** a DRA claim shared by several pods wasn't tested with AMD's driver. The generic plugin's 0.2.0 image had 36 high-severity CVEs in a Trivy scan, so it can't be used as shipped.
- **Grade:** one session for the plugin and driver; published (Kubernetes documentation) for the counting; prototype for the shared pods.

### On a Strix Halo, an NPU engine ran in a restricted pod once three host problems were fixed, but only through a generic device plugin

- **Device:** the Strix Halo's NPU.
- **Evidence:** FastFlowLM, Lemonade's NPU engine, refused NPU firmware 1.0.0.166 (it needs 1.1.0.0 or later). K3s's containerd allowed 8 MiB of locked memory; `LimitMEMLOCK` at 64M failed and 128M worked. The NPU driver package from Lemonade's PPA didn't build for kernel 7.0; the kernel's own `amdxdna`, with firmware 1.1.2.65, worked. Then FastFlowLM ran in a restricted pod given `/dev/accel/accel0` by the generic device plugin, its memory limit bounding the NPU's memory. No AMD-supported route gives a pod the NPU, since AMD's DRA driver doesn't publish it; without `/dev/accel`, FastFlowLM v1.0.11 in Lemonade v2026.47.1 reported "Requires AMD XDNA 2 AMD NPU".
- **Conditions:** 2026-11-24, K3s on kernel 7.0; the working run's FastFlowLM version wasn't recorded.
- **Limits:** functional only, no speed. FastFlowLM ignores a request's `cache_prompt` (from its source); its cache turns off only for the whole engine. An engine per label is measured to keep labels apart for llama.cpp only.
- **Grade:** one session.

### ROCm's udmabuf path lets Kubernetes see GPU memory on a Strix Halo, but slowed prefill 5.5% and decode 3.9%, and once crashed the host on kernel 7.0

- **Device:** the Strix Halo's GPU, on ROCm.
- **Evidence:** with `HSA_USE_UDMABUF=1`, the pod's `memory.current` read 4,283 MiB, against 653 MiB on the default path; `memory.available` fell 4,308 MiB, and a 2 GiB limit OOM-killed the engine during the load. Prefill fell from 2,313 to 2,186 tok/s and decode from 64.32 to 61.84 tok/s (n = 5), likely because udmabuf hands the GPU scattered 4 KiB pages where the default path allocates contiguous chunks of up to 4 MiB (from the source, untested). Once, on kernel 7.0.14, a ROCm engine on this path, started outside the harness, set off a warning in the GPU driver's buffer import, then corrupted kernel memory, and the host panicked; from the warning's site and the source, the likely cause is a udmabuf bug fixed in Linux 7.2, not in 7.0's stable releases. It wasn't reproduced; `shmem_enabled` then wasn't recorded, and about 8 runs at `never` earlier that day were clean.
- **What it needs:** `/dev/udmabuf` beside `/dev/kfd` and the render node, so the `kvm` group as well as `render`, and udmabuf's `size_limit_mb` above the largest allocation (at its default of 64, the model didn't load).
- **Conditions:** llama.cpp b12644 on TheRock 10.2.0, Qwen3-4B, `-ngl 99 -c 8192`, a 1,987-token prompt, 256 output tokens; privileged pods; `shmem_enabled` at `never`.
- **Limits:** the bug needs 2 MiB pages, which ROCm gets only with `shmem_enabled` at `within_size` or `always` (from the source and a probe), so on 7.0 the settings that avoid it also leave every page at 4 KiB. The fix isn't marked for stable, which ended at 7.0.14, so only a distribution backport brings it to 7.0. Lemonade 2026.48.3's ROCm b12223 on TheRock 10.1.0 predates this path. Unprivileged pods weren't tested.
- **Grade:** one session.

## 5. What does hosting an agent cost?

### Coder hosted Claude Code in a restricted container with no Lemonnetes code, and the shared prompt cache cut a repeated call's first token from 10.150 s to 0.041 s

- **Device:** a second Strix Halo's CPU, shared with other users.
- **Evidence:** Coder's own Helm chart hosted Claude Code in a workspace pod from a 160-line template and 100 lines of namespace, RBAC, and NetworkPolicy YAML, under restricted Pod Security (uid 1000, no capabilities, no ServiceAccount token); a request from it to the internet got no HTTP response. Claude Code's first call sent 9,460 prompt tokens for a one-word task, TTFT 10.150 s; a repeat reused 9,459 from llama-server's cache, TTFT 0.041 s (15,108 ms and 2,865 ms of API time, by Claude Code's count). Every usage count it received was 0: Lemonade's Messages route doesn't ask llama-server for usage when it streams. A Write-and-Bash task (write a Python file, run it, report the output) took 3 turns and 27,003 ms of API time. For an unknown model, Claude Code assumed a 1,000,000-token context, against the engine's 32,768, until `CLAUDE_CODE_MAX_CONTEXT_TOKENS` was set.
- **Conditions:** 2026-12-01; kind v0.33.0 (Kubernetes v1.35.8, containerd 2.3.4, kernel 7.0.0-42-generic), other users holding 97 of 125 GiB; Coder 2.40.0 with PostgreSQL 17; Claude Code 2.1.334 on `node:24-bookworm-slim`; the workspace at 250m CPU and 512 MiB requested, 2 CPUs and 2 GiB limits, reaching only cluster DNS, Coder, and Lemonade; Lemonade 2026.48.3, llama-server b12233 on the CPU, Qwen3-0.6B Q4_0 at `ctx_size` 32,768, called directly, not through the gateway; each check once.
- **Limits:** times on a shared host are observations. Not measured: the workspace's memory, CPU, and start time, the gateway, per-person keys, a real-task model, a GPU, a long session, or typing in Coder's browser terminal.
- **Grade:** one session.

### On a Strix Halo's GPU, Qwen3.6-35B-A3B and gpt-oss-120b each passed 15 of 15 Claude Code tasks and recalled a planted code after compaction

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-claude-tasks.dark.svg">
  <img alt="Five small tasks, 3 times each, on a Strix Halo's GPU. Passed of 15: Qwen3.6-35B-A3B 15, gpt-oss-120b 15, Qwen3-Coder-30B-A3B-Instruct 14, Qwen3-30B-A3B-Instruct-2507 10, and gpt-oss-20b 10." src="assets/findings-claude-tasks.light.svg" width="720">
</picture>

- **Evidence:** five small tasks, each judged by its test, 3 times per model:

| Model and quantization | Passed, of 15 | Per task: implement, bug fix, flag, rename, CSV | Wall time, median (p10–p90) | Later calls' TTFT, median (p90), n | First call's TTFT | Later prompt cached, median |
| --- | --- | --- | --- | --- | --- | --- |
| Qwen3.6-35B-A3B, UD-Q4_K_XL | 15 | 3, 3, 3, 3, 3 | 28.3 s (22.1–41.8) | 0.30 s (0.53), 106 | 9.1 s | 0.988 |
| Qwen3-Coder-30B-A3B-Instruct, Q4_K_M | 14 | 2, 3, 3, 3, 3 | 38.9 s (28.7–46.5) | 0.32 s (0.44), 189 | 10.4 s | 0.994 |
| Qwen3-30B-A3B-Instruct-2507, Q4_0 | 10 | 2, 2, 3, 2, 1 | 52.2 s (25.7–83.6) | 0.32 s (0.56), 192 | 9.1 s | 0.988 |
| gpt-oss-20b, Q4_K_M | 10 | 3, 3, 1, 0, 3 | 46.8 s (17.2–168.5) | 0.21 s (0.28), 122 | 5.3 s | 0.985 |
| gpt-oss-120b, Q4_K_M | 15 | 3, 3, 3, 3, 3 | 27.8 s (17.7–55.1) | 0.51 s (0.73), 160 | 0.40 s, previous run's prefix cached | 0.989 |

- **Failures,** one cause each, by precedence (parser error, files outside the repository, the 30-turn cap): Qwen3-Coder-30B-A3B-Instruct's 1 (implement) and Qwen3-30B-A3B-Instruct-2507's 5 (CSV twice, implement, rename, and bug fix, which also hit the cap) used files under `HOME` instead of the repository, Claude Code's working directory, and reported success, the latter's including Claude Code's own `~/.claude/projects/`. Of gpt-oss-20b's 5, 4 ended on HTTP 500s from llama-server's output parser, "The model produced output that does not match the expected peg-native format" (rename 3 times, flag once; 43 such responses over 5 runs, plus 7 mid-stream errors), and 1 hit the cap (flag, no test added). No other model got an HTTP error, no run ran out of context or timed out, and one gpt-oss-20b run passed after hitting the cap.
- **Cache and memory:** a session's first call read Claude Code's instructions and tools, a median of 9.6K–9.8K tokens (7.8K with gpt-oss-20b's tokenizer); later calls read 98.5–99.4% from the slot's cache. gpt-oss-120b loaded in 16.8 s, left 3,076 MiB of the 64,043 MiB of GTT free, and peaked at 61,055 MiB in use (sampled every second); available host memory fell as GTT rose, so nothing spilled.
- **Compaction,** one session per model, Claude Code's context at 24,576 tokens, 8,192 below the engine's:

| Model | Compacted on turn | Summaries, all non-empty | Kept the planted code | Asked for the code without reading a file |
| --- | --- | --- | --- | --- |
| Qwen3.6-35B-A3B | 2 | 3, of 2,329–4,471 characters | 3 of 3 | Correct |
| Qwen3-30B-A3B-Instruct-2507 | 2, after turn 1 hit its 5-turn cap | 2, of 1,877–2,283 characters | 2 of 2 | Correct |
| Qwen3-Coder-30B-A3B-Instruct | 1 | 2, of 2,463–2,508 characters | 1 of 2 | No answer: it called Read and Bash and hit the 3-turn cap |
| gpt-oss-20b | 2 | 3, of 1,908–5,041 characters | 0 of 3 | A code it invented |
| gpt-oss-120b | 1 | 2, of 3,087–3,862 characters | 1 of 2 | Correct |

- **Output budget:** with `CLAUDE_CODE_MAX_CONTEXT_TOKENS=24576` alone, Claude Code, reserving its default output budget inside that context, refused turns 1 and 2 as too long without sending a request; the table is from the run that added `CLAUDE_CODE_MAX_OUTPUT_TOKENS=4096`.
- **Conditions:**
  - 2026-12-01; Lemonade 2026.48.3 in a privileged pod on Vulkan, llama-server b12233, `radv_clear_lds=true`; `ctx_size` 32,768 with `--parallel 2 --kv-unified`, so one request could use all 32,768 tokens, as the chart's `ctxSize: 32768` gives; `--cache-ram 0 --no-cache-idle-slots`; no `-ngl`, `-fa`, `-b`, or `-ub`. Unsloth's files from Lemonade's registry: Qwen3.6-35B-A3B UD-Q4_K_XL with its F16 `mmproj`; Qwen3-Coder-30B-A3B-Instruct, gpt-oss-20b, and gpt-oss-120b (two files) at Q4_K_M; Qwen3-30B-A3B-Instruct-2507 at the registry's Q4_0. Each loaded before its run's clock started.
  - Claude Code 2.1.334 from npm, in a host-network `node:24-bookworm-slim` container (Node 24.23.0, Debian's Python 3.11.2, pytest 7.2.1, and Git 2.39.5), with a new `HOME` per run apart from the repository, calling Lemonade's `/v1/messages` at Lemonade's URL and key, with the five model variables [design.md](design.md#claude-codes-settings) lists set to the model under test, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, `CLAUDE_CODE_ATTRIBUTION_HEADER=0`, `DISABLE_AUTOUPDATER=1`, and no `CLAUDE_CODE_MAX_CONTEXT_TOKENS` for the tasks.
  - Each run: `claude -p "<task>" --output-format stream-json --verbose --max-turns 30 --allowedTools Read Write Edit Bash`, then the test in the same image without network, original test files restored. Tasks, each in a new Git repository, each test checked to fail at the start and pass with a reference fix: implement `slugify` (5 tests); fix an off-by-one in `moving_average` (3 tests); add a tested `--shout` flag to an argparse CLI (a hidden test passes, and the test file names `--shout`); rename `calc_total` to `compute_invoice_total` across three modules and the tests (a hidden test passes, and no `calc_total` remains); sum a 40-row CSV's `amount` column, with quoted commas, to 46,924.
  - The first four models ran in 3 blocks, each a random permutation of the 20 model-task pairs. gpt-oss-120b then ran its 15 in a random order of its own, and its compaction session, on one loaded engine, with GTT read every second to stop it below 256 MiB free. Per call, tokens and TTFT came from Lemonade's log, and prompt size from llama-server's slot release.
  - Compaction: `CLAUDE_CODE_MAX_CONTEXT_TOKENS=24576` and `CLAUDE_CODE_MAX_OUTPUT_TOKENS=4096`; turns of `claude -p --max-turns 5 --allowedTools Read`, `--continue` after the first, each reading a file of about 4,250 words, the first holding the code; after the `compact_boundary` event, a `--max-turns 3` turn asked for it from memory.
- **Limits:** one host; n = 3 per model and task; one compaction session per model; small synthetic tasks; `HOME` apart from the repository, where a workspace puts projects inside home; Lemonade direct, without the gateway or Coder; without `-fa on` and `-b 2048 -ub 2048`; gpt-oss-120b not interleaved, so its first calls usually found the previous run's prompt cached and don't compare.
- **Grade:** one session, with the runs in randomized order.

### Through the gateway on a Strix Halo's GPU, with Claude Code's answers capped, Qwen3.6-35B-A3B passed 15 of 15 tasks at each of four settings and never compacted in 60 runs

- **Evidence:** the previous finding's tasks, 15 runs per setting, by Claude Code in a Coder workspace through the gateway with a person's key, its context (`CLAUDE_CODE_MAX_CONTEXT_TOKENS`) at the engine's `ctxSize` and its output cap (`CLAUDE_CODE_MAX_OUTPUT_TOKENS`) an eighth of that, as the agents template sets them. The first setting is `demo.yaml`'s:

| Engine setting | Context and output cap | GTT in use | Passed, of 15 | Compacted | Wall time, median (min–max) | Later calls' TTFT, median (p90) | Later prompt cached, median |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `ctxSize` 32,768, 1 slot | 32,768 and 4,096 | 23,150 MiB | 15 | 0 | 28.4 s (22.1–104.4) | 0.40 s (10.8) | 0.983 |
| `ctxSize` 65,536, 1 slot | 65,536 and 8,192 | 23,815 MiB | 15 | 0 | 30.6 s (21.3–41.2) | 0.41 s (11.2) | 0.982 |
| `ctxSize` 65,536, 2 slots, `--kv-unified` | 65,536 and 8,192 | 25,224 MiB | 15 | 0 | 32.3 s (22.1–99.2) | 0.44 s (11.2) | 0.979 |
| The same, `preserve_thinking` false | 65,536 and 8,192 | 25,364 MiB | 15 | 0 | 36.5 s (21.8–47.1) | 0.44 s (11.3) | 0.976 |

- **Without the output cap** (first setting, context 32,768, a day earlier): 13 of 15 passed; every run compacted, 12 of them three times, where Claude Code stops with "Autocompact is thrashing: the context refilled to the limit within 3 turns of the previous compact, 3 times in a row"; median run 118 s; later calls' TTFT 1.99 s (p90 10.48 s, n = 132); 0.878 of a later prompt cached. Its first request was about 12,000 tokens, and its default output budget, reserved inside the context, left little room beyond it.
- More context, a second slot, and `preserve_thinking` false changed neither passes nor compactions; median wall time rose from 28.4 s to 36.5 s in run order.
- **Compaction,** one uncapped session per setting (8 turns of a 4,250-word file, the first holding a planted code, then a recall turn): the first and fourth settings compacted on turns 2 and 6 and recalled the code; the second never compacted, but didn't read the file on turn 1 and later said it never had; the third compacted on turn 6, its last summary keeping the code, but named another file as the first it read. One session each: possibilities, not rates.
- **Conditions:** 2026-12-02 (uncapped, 2026-12-01); Lemonade 2026.48.3 on Vulkan, llama-server b12233, `radv_clear_lds=true`, installed by the chart with the agents playbook's Qwen3.6-35B-A3B entry (unsloth's UD-Q4_K_XL with its F16 `mmproj`) and `engineParallel` 1 or 2, so `--ctx-size` was 32,768, 65,536, or 131,072; no engine flags, so Lemonade's Qwen3.6 defaults, `--temp 1.0 --top-p 0.95 --top-k 20 --min-p 0.00 --repeat-penalty 1.0` and `preserve_thinking` true; `--cache-ram 0 --no-cache-idle-slots`. Claude Code 2.1.334 in the agents workspace image with Python 3.13 and, for this run, pytest (the uncapped run's image had none, so its tests ran outside), its other settings the template's ([design.md](design.md#claude-codes-settings)); each run `claude -p "<task>" --output-format stream-json --verbose --max-turns 30 --allowedTools Read Write Edit Bash` in a new repository, the 15 in one random order for every setting. GTT read from the host; TTFT and cache reads from Lemonade's log.
- **Limits:** one host; n = 3 per task and setting; one compaction session each; the third and fourth settings shared one KV cache across their two slots with `--kv-unified`, which the chart now refuses; settings in sequence, so the wall-time rise isn't separated from drift; one uncapped failure couldn't run its tests for lack of pytest, so its 2 failures aren't the cap's alone, though its compactions are; small synthetic tasks, no long sessions, no one else on the engine.
- **Grade:** one session, with the runs in randomized order.

### At the demo's two slots of 131,072 on a Strix Halo's GPU, Claude Code finished the demo's task in 3 of 3 runs and never compacted

- **Evidence:** the demo's [coding task](playbooks/run-the-demo.md#the-coding-task), pasted verbatim, three runs one after another, the only load on the engine:

| Run | Wall time | Turns | Compacted | `code-runner_run` calls | Decode | Prefill | `engine_busy` | Chart tests after, of 318 before | Task's "done" |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | 635 s | 46 | 0 | 1 | 39.9 tok/s | 756 tok/s | 0 | 324 | yes |
| 2 | 1,270 s | 120 | 0 | 5 | 39.1 tok/s | 655 tok/s | 0 | 325 | yes |
| 3 | 260 s | 25 | 0 | 2 | 41.4 tok/s | 798 tok/s | 0 | 324 | yes |

- In every run, the first `code-runner_run` call came before any file was read, the chart's tests and `helm lint --strict` passed, and Claude Code committed, then checked `git log -1`.
- **Memory:** the engine took GTT from 35 MiB to 27,906 MiB of 64,042, with no fallback or OOM. A Radeon Pro W7900 at the same setting, on ROCm, held 27,933 MiB of VRAM.
- **Conditions:** 2026-12-07; Lemonade 2026.49.0 with llama-server b12633 on Vulkan; K3s v1.37.2+k3s1; the agents playbook's Qwen3.6-35B-A3B from the chart's catalog, `ctxSize` 131,072, and `engineParallel` 2, without `--kv-unified`, so the engine ran `--ctx-size 262144 --parallel 2 --cache-ram 0` and logged `n_slots = 2, n_ctx_slot = 131072, kv_unified = 'false'`; Claude Code 2.1.334 in the agents workspace, with `context_tokens` 131,072 and `max_output_tokens` 8,192. GTT read from `mem_info_gtt_used`; decode and prefill from Lemonade's metrics.
- **Limits:** one host; n = 3; one task; the runs in sequence, so their spread, 260 s to 1,270 s, isn't separated from drift.
- **Grade:** one session.

### Published agent sandboxes are small and mostly idle at the median, with a large tail

- **Device:** datacenter servers.
- **Evidence:** Ambar measured a median of 396 MB per container for mini-SWE-agent and 635 MB for a DABStep agent at task end; the median tool call touched 4–6% of it, and half of tasks used under 10.5% and 38% of a core. On its densest sandbox hosts, sandboxes reserved 93% and 96% of memory and used 68% and 57%, and interactive ones waited on their user 66–90% of the time; tiering and compressing idle memory fit 5.9 times as many agents per server, with task latency up about 6%. AgentSysBench reports a median sandbox peak of "about 0.8 GB", and one session peaking at 28 GB "during compilation and unit tests".
- **Conditions:** Ambar: 100 SWE-bench Verified and 100 DABStep tasks with Qwen3-235B-A22B-Instruct on 8 A100s, and eight one-day sandbox workloads. AgentSysBench: 10 applications, sandboxes and engine on one NVIDIA GPU server, in Docker; method not stated.
- **Limits:** datacenter setups, with no agents on an APU or beside an engine on one chip.
- **Grade:** published: Can et al., "Ambar: Memory Management for Agentic AI Sandboxes at Scale", arXiv 2611.35212; Chang et al., "From LLM Inference to Agentic Workloads" (AgentSysBench), arXiv 2608.15127.

### One out-of-memory kill in a container ends every process in it

- **Device:** the Strix Halo's CPU and memory.
- **Evidence:** when a pod of many agents reached its memory limit, Kubernetes killed the whole container, test harness included: with cgroup v2, the kubelet sets `memory.oom.group=1` on every container unless its configuration sets `singleProcessOOMKill: true`. So a workspace at its limit loses the agent and its tools together (derived).
- **Conditions:** K3s v1.37.2+k3s1, 2026-11-30; one run.
- **Grade:** one session, and published (Kubernetes documentation).

### A new sandbox reached the internet and the API server before its NetworkPolicy applied; waiting until it reaches neither cluster DNS nor the internet made a sandbox's start 2.90 s

- **Device:** the Strix Halo's CPU, shared with other users.
- **Evidence:** through the code runner, a new sandbox's program reached 1.1.1.1 on port 443 and the API server, then failed to reach the gateway, though its namespace and agent-sandbox's own policy denied all traffic; a pod started earlier in the namespace was refused all three. Ready only once it reaches neither cluster DNS (TCP 53) nor 1.1.1.1, checked once a second, a sandbox's every connection failed, and it was ready 2.90 s after its claim (1.90–2.92 s, n = 20), against 0.90 s (0.90–1.39 s, n = 10) without the check and 1.90 s (0.91–2.92 s, n = 10) checking the API server alone, which was refused about a second earlier. With one sandbox in agent-sandbox's warm pool, a call 5 s after the last ran 63 ms after its claim (57–64 ms, n = 15); back to back, the first ran after 65 ms and the next 19 after 0.97 s (0.84–2.09 s), outrunning the refill. No two calls shared a pod, and none stayed waiting.
- **Conditions:** 2026-12-02; kind v0.33.0, Kubernetes v1.35.8, kindnetd v20260820, agent-sandbox v1.0.12, Python 3.14 in the sandbox, host kernel 7.0.0-42; the check tried each address with a 0.3 s connect timeout, where the chart waits 2 s; the code runner's time from creating the claim to Ready, sequential calls, one sandbox at a time.
- **Limits:** one network plugin; others may apply policy earlier or later.
- **Grade:** one session.

### Without Node.js, the docs fetcher kept none of a page's links on kubernetes.io or helm.sh; with Node.js, it kept them, for 165 MiB more in its image

- **Device:** a host's CPU, fetching over the internet.
- **Evidence:** mcp-server-fetch 2026.11.27 converted three pages to Markdown with readabilipy's Python extractor, as the docs fetcher runs, and with Mozilla's Readability.js under Node.js, counting output links against the page's `<main>` links that aren't same-page anchors:

  | Page | Links in `<main>` | Python extractor: links, characters | Readability.js: links, characters |
  | --- | --- | --- | --- |
  | kubernetes.io, the NetworkPolicy API reference | 51 | 0, 69,251 | 35, 71,775 |
  | helm.sh, Using Helm | 18 | 0, 19,156 | 23, 20,321 |
  | docs.github.com, workflow syntax | 232 | 235, 237,191 | 235, 237,191 |

  docs.github.com answered the request for Markdown with Markdown, so neither extractor ran. Node.js 26.14.0's binary is 152,852,192 bytes, and Readability.js's 30 packages, jsdom 31.0.1 and @mozilla/readability 0.6.0 among them, 19,948,564 bytes; the image without them unpacks to 112,183,808 bytes.
- **Conditions:** 2026-12-02; Python 3.12; the amd64 image.
- **Limits:** three pages, once each; whether models navigate worse without links isn't measured.
- **Grade:** one session.

## 6. Does a workstation's owner notice?

### Under busy agents and an engine, 66.4% of the owner's frames ran more than 1 ms late, until the owner's session got a higher CPU weight

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-frames-late.dark.svg">
  <img alt="Under 48 busy agents and a decoding engine, 66.4% of the owner's frames finished more than 1 ms late with the default CPU weights, and 3.8% with CPUWeight=10000 on user.slice: 62.4 points fewer, with a 95% confidence interval of 58.6 to 66.2 points." src="assets/findings-frames-late.light.svg" width="720">
</picture>

- **Device:** the Strix Halo's CPU for the owner's probe and the agents, its GPU for the engine.
- **Mechanism:** the kubelet gives all pods (`kubepods.slice`) a CPU weight of 1,250, against 100 for the owner's session (`user.slice`), so under contention pods outweigh the owner 12.5 to 1. That weight scales with allocatable CPU at 1,024 shares per CPU, so `systemReserved.cpu` brings it under 100 only at 2.5 allocatable CPUs or fewer (derived). Upstream: [kubernetes issue 139790](https://github.com/kubernetes/kubernetes/issues/139790), its fix open on 2026-12-01.
- **Evidence:** a probe in the owner's session looped frames (sleep 16 ms, compute 4 ms) beside 48 busy agents and a constantly decoding engine. Over 5 randomized blocks, 66.4% of frames finished more than 1 ms late (median 2.10 ms, 99th percentile 4.43 ms). With `CPUWeight=10000` on `user.slice`, 3.8% did: 62.4 points fewer [−66.2, −58.6], Holm-corrected p = 1.7 × 10⁻⁵; the median was 0.11 ms and the 99th percentile 3.10 ms, 0.698 of before [0.634, 0.769]. In an earlier session, the worst frame went from 45.5 to 4.1 ms late, and the engine decoded at 44.8 tok/s with the weight against 43.8 without.
- **Conditions:** 2026-12-01 (earlier session 2026-11-30); a Python probe at default scheduling class and priority, 60 s per run; section 2's agents; on an idle host, the median frame was 0.14 ms late.
- **Limits:** wake-ups over 1 ms late rose with the weight in all 5 blocks, from 0.17–0.37% to 0.59–0.70% of samples, for unknown reasons. The weighted 99th percentile, 3.09–3.12 ms in every block, matches the scheduler's default time slice for 32 CPUs (0.75 ms × 4), a hypothesis. A synthetic probe stood in for real applications, 1 ms isn't a perception threshold, and the owner's GPU use wasn't tested.
- **Grade:** replicated.

## 7. What do real chat and agent workloads look like?

### People driving coding agents leave the model idle for 71.4% to 97.1% of a session, and agents call it one request at a time

- **Device:** cloud model APIs and a public inference service.
- **Evidence:**
  - FreeInference: the user was idle 49.1% of session time, tools ran 22.3%, and the model decoded 18.3% and read prompts 10.3% (means over sessions); 6.8% of sessions used subagents, and 79.5% of fan-outs spawned one child. TraceLab: 92.3% human thinking, 4.8% tools, 3.3% model generation.
  - GitHub Copilot's coding agent: model calls 1.2 s apart at the median within a turn (95th percentile 37 s) and 172 s across turns (95th percentile 4,500 s); tool calls 166 ms at the median and 79 s at the 99th percentile; 1.15 model calls in flight in the median turn (90th percentile 1.4); 93% of tool batches a single call.
- **Conditions:** FreeInference: a provider's trace of human-driven coding-agent sessions on a public service, 3.5 months, 13 harnesses. TraceLab: 43 developers' own Claude Code and Codex logs, 4,265 sessions. Copilot: the first week of June 2026, 13.5 million sessions, US regions, from the paper's first version, cited throughout.
- **Limits:** no study reports one team's arrivals or one person's requests in flight.
- **Grade:** published: Nixon et al., "From Requests to Sessions" (FreeInference), Zenodo, 2026-11-03; Zhu et al., "TraceLab", arXiv 2606.30560; Liu et al., "Agentic Coding in the Wild", arXiv 2608.00101v1.

### Agent calls carry 56,210 to 122,100 prompt tokens at the median, and most of each prompt repeats the previous call's

- **Device:** cloud model APIs and a public inference service.
- **Evidence:**
  - Copilot's median call sent 68K prompt tokens, 63K from the provider's cache, and got 247 back, in a median session of 15 calls; from one public day (2026-06-04, 55,143 sessions) we computed 56,210 prompt tokens (47,205 cached), 175 output tokens, and 11 calls per session. In Copilot, 7.8% of sessions compacted, holding 44.2% of tokens, and the next call lost a median 66.1% of its hit rate.
  - FreeInference's median request had 122.1K input tokens, 493 uncached, and 222 output tokens; its hit rate was 97.2% after a tool ran, 84% after user idle time, and 19% after more than an hour. Replayed through a simulated cache, 15-minute retention left 58.6% more new prefill than a cache that never evicts, 30 minutes 34%, 1 hour 21%, and 1 day about 1%, with 1 hour needing 2.1 times the storage of 15 minutes.
  - In TraceLab, 95.7% of input tokens came from providers' caches.
- **Limits:** providers retain caches 5 minutes to 1 hour, so these hit rates understate a session's reuse.
- **Grade:** published (as above), plus our computation from Copilot's public data (GitHub Copilot Coding Agent Traces, Azure Public Dataset).

### Published chat is sparse and short, follows the working day, and comes mostly from a few users

- **Device:** cloud services and organizations' own chat services.
- **Evidence:**
  - BurstGPT's ChatGPT conversation service averaged 0.016 requests a second over 231 days, at a provider with over 3,000 users across conversation and API services (our computation from the v2.0 release; the paper's 0.019 matches only its first, 61-day file). In its one file with conversation IDs (110 days, 55,920 conversations), 75.4% had four requests or fewer, 131 s apart at the median. Chat ran at 4.1 requests an hour at 06:00 and 203.1 at 16:00 (our computation).
  - Median prompts were 448 tokens (ChatGPT) and 654 (GPT-4) in conversation logs, and 229 and 568 in API logs; median answers 168 and 319, and 12 and 44.
  - Copilot's agent activity peaked by day at 4–5 times its overnight baseline (US regions).
  - The busiest 20% of users consumed 69.4% of tokens in a hospital's employee chatbot (InternalGPT) and 61.9% in a health system's (Scout).
  - Prompt reuse is short-lived and mostly within one user. In Alibaba's consumer-chat trace, an unlimited cache hit 62%, 80% of reuses came within 10 minutes, and reuse between users was low ("users tend to customize their own system prompts"); its business-API trace hit 54%, 80% within 10 seconds. On Chutes, 99% of reuse, per user and model, came within 15 minutes, over a period not stated. Anthropic and OpenAI share prompt caches only within an organization or workspace; an ICML 2025 audit found caches shared across users at seven API providers, OpenAI's text-embedding-3-small API among them, since patched.
- **Limits:** no public trace comes from a self-hosted team of tens to hundreds, or reports one person's requests in flight. That a label-wide cache keeps most of the reuse is our inference.
- **Grade:** published (BurstGPT, InternalGPT, and Scout; "KVCache Cache in the Wild", Alibaba's traces, two weeks, with results from one representative day each; "A Year in LLM Serving", Chutes; the providers' documentation, read 2026-12-01; Gu et al., "Auditing Prompt Caching in Language Model APIs", ICML 2025), plus our computation from BurstGPT's public data.

## 8. What does Lemonnetes add, or cost, compared with running Lemonade alone?

Lemonnetes's additions over Lemonade (a key per person bound to one label, routing by its exact label, refusal of clients' cache and slot controls, and revocation) are design ([design.md](design.md#the-gateway)), checked by randomized concurrency tests of control's routing and revocation; in the prototype, a conversation with a forged routing header reached only its label's trusted engine, 20 of 20. [Section 3](#3-what-does-keeping-labels-apart-cost) measures their cost; below, the gateway's and Kubernetes'.

### The prototype's gateway held 24 MiB of memory at idle, beside 1.4 GiB for Kubernetes itself

- **Device:** Strix Halo hosts; memory and CPU only.
- **Evidence:** the prototype's gateway, control in its process, held 24 MiB resident at idle, and in another run, serving two engines, idled at 15.5m of CPU and 24.1 MiB over 60 s. The K3s server process held 860 MiB, at 8% of a core averaged since start; with containerd and its shims, K3s held 1.4 GiB, as the source rounds it. An idle Lemonade server (v2026.48.3, CPU only, no model) held 26 MiB and 0.05% of the CPU. In a later two-host run (2026-11-20, one idle working-set sample), kube-prometheus-stack 93.4.1 with the Perses dashboard chart 0.24.0 held 253 MiB across both hosts, Prometheus 92 MiB of it, all admitted by restricted Pod Security.
- **Conditions:** 2026-11-19, K3s v1.37.2+k3s1, the engine idle; resident memory from `ps`, one sample each; the Lemonade sample from a second Strix Halo.
- **Limits:** resident memory, not proportional set size; the prototype's gateway, not the release's; Coder's footprint unmeasured.
- **Grade:** prototype.

### On a Strix Halo's GPU, the gateway added 0.7 ms at the median to a streamed request's first event, TLS handshake included

- **Evidence:** 10 pairs of streamed `/v1/messages` requests, one straight to Lemonade's pod and one through the gateway, after a warm-up pair. To `message_start`, sent once Lemonade has read the prompt, the direct path took 1.664 s and the gateway added 0.7 ms (p10 −6.9 ms, p90 +6.5 ms); to `message_stop`, 0.5 ms (p10 −8.3, p90 +7.4). Lemonade's own TTFT differed by −2.5 ms between paths. In the Claude Code task runs, the gateway's `request_opened` event to the engine's slot launch took 32.4 ms (p90 36.4 ms, n = 133), a span that also covers Lemonade's routing and tokenizing about 12,000 tokens, so an upper bound on the gateway's share.
- **Conditions:** 2026-12-01; Lemonade 2026.48.3 on Vulkan, llama-server b12233, `radv_clear_lds=true`, Qwen3.6-35B-A3B UD-Q4_K_XL with one slot and 32,768 tokens; the gateway as the chart ran it that day, one replica, same host. Each request a new `curl` process and connection, a new prompt of about 2,000 tokens, `max_tokens` 64: plain HTTP to the pod's port 13305 with Lemonade's key, or HTTPS to the gateway's Service with a person's key, TLS and key check included. Paths alternated first, pair by pair.
- **Limits:** the spread between pairs, about ±7 ms, is ten times the median difference, so the gateway's cost is below this run's resolution. One request at a time, no load. The gateway logs no time to first token, so the 32.4 ms isn't split.
- **Grade:** one session.

### On the CPU, a standard proxy carrying Lemonnetes's checks added 3.1 to 3.5 ms to the first token

- **Device:** a Strix Halo's CPU.
- **Evidence:** in the prototype, Envoy 1.40.2 and agentgateway 1.7.0 each ran a 740-line Rust plugin with Lemonnetes's label routing, field checks, two-band scheduler, and revocation. Envoy added 3.1 ms to the first token at the median and 4.4 ms at the 95th percentile, 1.2 ms of it the plugin's two hooks over TLS; agentgateway added 3.5 ms. Envoy failed open: when the plugin refused a 5 MiB message and closed its stream, Envoy forwarded the request by the client's own routing header. agentgateway ended cut streams without an error event.
- **Conditions:** 2026-11-20; two llama.cpp server containers (build 12464, `--parallel 2 --kv-unified --cache-ram 0`, 4 threads each) serving Qwen2.5-0.5B-Instruct Q4_K_M; 60 fresh connections per path, interleaved.
- **Limits:** proxies with a plugin, not Lemonnetes's gateway; CPU only, a 0.5B model. Lemonnetes's own gateway also ends a silent or failed stream by aborting it, adding no error event and no final event such as `[DONE]`.
- **Grade:** prototype.

## 9. What does serving from several hosts take?

These come from one several-hosts install on 2026-12-02: a K3s v1.37.2+k3s1 server and three agents, the W7900, 860M, and 890M hosts, over 1 GbE, with Lemonade v2026.49.0, zot v2.1.23 on the server, and Qwen3-4B-Instruct-2507 Q4_K_M. The server ran zot, the gateway, and the download Job; its GPU served nothing.

### Over 1 GbE, a 2.5 GB model reached three hosts in 66 s at once from the registry, and a host in 24 s from another host

- **Device:** the hosts' container runtimes and the server's registry.
- **Evidence:** the model's image, 2,497,301,447 bytes, pulled to three hosts at once from zot in 66.1, 66.2, and 66.3 s by the kubelet's count, about 113 MB/s in all (derived). With its copy removed, one host pulled it again in 23.8 s, about 105 MB/s (derived), with no request in zot's log, so through K3s's embedded registry from another host. The 104 MB Vulkan build pulled in 3.8 s. The download Job downloaded, checked, packed, and pushed the model and the Vulkan build in about 45 s.
- **Conditions:** one uncompressed file per layer; every host's `registries.yaml` naming the registry under `mirrors`, so the embedded registry is tried first.
- **Limits:** one run each, one LAN; the concurrent pulls shared the server's link, each taking about three times a single pull.
- **Grade:** one session.

### A ROCm build for gfx1100 is a 13.1 GB image, 11 GB of it ROCm's runtime, and took 125 s to install, 115 s to push, and 129 s to pull

- **Device:** the W7900 host's W7900 (gfx1100).
- **Evidence:** `lemonade backends install llamacpp:rocm` downloaded 3.0 GB in 125 s and wrote llama.cpp b12644 (1.7 GB) and TheRock's ROCm 10.2.0 for gfx1100 (11 GB). The build Job packed both as a 13,130,578,893-byte, 2-layer image and pushed it to zot in 115 s; its first push failed at exactly 60 s, zot's default timeout, which the chart raises to an hour. The host's Lemonade pod pulled it in 129.4 s, about 101 MB/s (derived). Without a GPU in the pod, Lemonade refused the install ("Cannot install llamacpp:rocm on this system: Unsupported GPU"), while the CPU and Vulkan builds installed.
- **Conditions:** the build Job held one of the host's GPUs, with its Lemonade stopped.
- **Limits:** one family; one run each.
- **Grade:** one session.

### On a host with a W7900 and a 780M, the device plugin gave a pod the 780M once in five times

- **Device:** the W7900 host, whose device plugin offers both GPUs as `amd.com/gpu`.
- **Evidence:** five pods requesting one GPU got the W7900, W7900, W7900, 780M, and W7900, by Lemonade's system info. The 780M pod mounted a gfx1100 ROCm build; the chart stops such a pod before Lemonade starts, naming the family it got, and with the host's family set to gfx1103, a pod that got the W7900 stopped the same way.
- **Limits:** five assignments.
- **Grade:** one session.

### Twelve sessions on three hosts each stayed on their own host, with 97% of each later prompt read from the cache

- **Device:** the W7900 on ROCm, and the 860M and 890M on Vulkan, an engine each for keys with no tags.
- **Evidence:** three sessions' first requests, sent at once, landed on different hosts, and each next request went to its own host, which had cached all but 1 of its 429 or 430 tokens: prefill took 13, 39, and 33 ms, against 243, 1,367, and 811 ms the first time, on the W7900, 860M, and 890M. Twelve sessions then sent three rounds of a growing conversation at once: the first put 4 on each host, filling each engine's 4 slots, all 12 stayed on their first host, and in rounds 2 and 3, 97.2–97.6% of each prompt was cached (median 97.6%, n = 24), the rest the new turn. Rounds took 9.1, 3.7, and 3.6 s. Decode at 128 tokens, one request each: 137.9 tok/s on the W7900 (ROCm), 28.5 on the 860M, and 33.6 on the 890M (Vulkan).
- **Conditions:** prompts of about 430 tokens; 64-token answers in the twelve-session run; temperature 0; the gateway that day moved a session only when its engine admitted no more, at 4 running and 32 waiting.
- **Limits:** no load made a session move; one run; three different GPUs, not a general comparison.
- **Grade:** one session.

### On the Strix Halo's CPU, switching a host that served alone to several took 124 s; requests failed for 21 s, and one got no answer for 120 s

- **Device:** the Strix Halo's CPU, with K3s v1.37.2+k3s1 in Docker through k3d: a server and two agents, each a container.
- **Evidence:** a request went through the gateway every half second, one at a time, while `l8s node add` switched the server to several hosts and then added an agent. The switch took 124 s, with 173 requests. Requests failed for 21.1 s from 2 s in, as the first upgrade restarted the server's Lemonade. One request, started 92 s in, during the second upgrade, got no answer until the client stopped it at 120 s. The slowest success took 0.9 s. On a server serving as several hosts from the start, adding a host took 29 s, with 45 requests, and removing it took 19 s, with 30 requests; none failed, and the slowest took 0.6 s.
- **Conditions:** 2026-12-16; Lemonade v2026.50.10; Qwen3-0.6B on the CPU at a 4,096-token context, as an engine with no tags and one tagged `finance`; 2 output tokens per request; a 120 s client timeout; CI's e2e-grow job.
- **Limits:** one run each; k3d's containers share one machine, unlike hosts on a LAN; while a request hung, no other was sent.
- **Grade:** one session.

## What we haven't measured

- **Devices:** discrete GPUs' memory and sharing (beyond the W7900's decode speed and ROCm build in [section 9](#9-what-does-serving-from-several-hosts-take)); NPUs' speed, and an NPU engine per label keeping labels apart; benchmarks on CPU-only hosts; Windows hosts, where Rancher Desktop's K3s gives pods no GPU.
- **Capacity:** the gateway under load (concurrent streams, TLS handshakes, added latency); how many people one host serves, with no public trace of a team's arrivals or one person's requests in flight, and our runs one request at a time per engine; chat's time between tokens while agents re-read prompts, which a replay of traces with prefix hashes, such as FreeInference's, would give.
- **Agents:** a workspace's memory, CPU, and start time, and Coder's footprint, on a Strix Halo; real agents beside an engine, where every load here is synthetic.
- **Models and memory:** models larger than Qwen3-30B-A3B beyond Qwen3.6-35B-A3B and gpt-oss-120b; a GTT cap above 62.5 GiB; an engine per label against one engine serving several labels.
- **The cache-off cost at 32K, 64K, and 128K tokens:** the longest fully recorded turn is 34,708 tokens (section 3), and cache-off runs reach 17,606, while the published median agent calls, 68K (Copilot) and 122.1K (FreeInference), are 2.0 and 3.5 times longer (derived).
- **Agent Router (formerly Envoy AI Gateway) v1.3.0 against the gateway** on one host.
- **A host lost under load:** how long requests still reach its engine, and how its streams end.
- **A workstation owner's real applications,** such as a browser, a video call, and a build, and their GPU use beside the engines; and the host's wall power, noise, and heat.
- **The settings Kubernetes derives from pod requests,** instead of hand-written CPU weights; **variation between days**; and **partial-prompt probes** of the prompt cache's timing.
