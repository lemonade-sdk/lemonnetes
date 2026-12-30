# What we measured, and how far to trust it

The measurements the other docs cite, for anyone checking the evidence: ours, an earlier private prototype's, and published studies', grouped by the question each answers. Each finding gives what was measured, its setup, its result, and its date.

## At a glance

The headline findings, each with its grade.

- **[Speed alone](#on-a-strix-halos-gpu-with-the-engine-alone-qwen3-4b-decodes-at-7019-toks-and-qwen3-30b-a3b-at-8000-toks-after-a-2k-token-prompt-after-a-16k-token-prompt-the-first-token-takes-16157-s-and-19974-s):** on a Strix Halo's GPU, Qwen3-4B decodes at 70.19 tok/s and Qwen3-30B-A3B at 80.00 after a 2K-token prompt. *Replicated.*
- **[GPU memory](#on-a-strix-halo-the-gpus-memory-is-system-memory-capped-at-625-gib-and-lemonades-default-context-fills-it):** GTT is capped at 62.5 GiB, and Lemonade's default context fills it. *One session.*
- **[Busy agents](#busy-agents-slow-the-engine-even-when-they-move-no-memory-and-more-when-they-do):** 48 busy agents cut decode to 0.506–0.740 of the engine alone; an engine CPU weight of 10,000 and a 16-CPU agent cap [won back](#cpu-priority-for-the-engine-and-a-cpu-cap-on-the-agents-recover-part-of-the-loss-at-a-cost-to-the-agents) 1.229 times. *Replicated.*
- **[Prompts told by timing](#a-shared-engine-tells-one-person-whether-another-person-sent-a-given-prompt):** a shared engine read a correct guess at another person's prompt in 28.0–41.1 ms, a wrong one in 931–1,152 ms. *One session.*
- **[An engine per label](#each-labels-engine-holds-its-own-copy-of-the-models-weights):** a second copy of the weights, 3,645 MiB for Qwen3-4B. *One session.*
- **[GPU memory Kubernetes misses](#on-a-strix-halo-kubernetes-doesnt-see-the-gpus-memory):** an engine's 40,155 MiB of GTT raised its pod's `memory.current` 158 MiB. *One session.*
- **[Claude Code through the gateway](#through-the-gateway-on-a-strix-halos-gpu-with-claude-codes-answers-capped-qwen36-35b-a3b-passed-15-of-15-tasks-at-each-of-four-settings-and-never-compacted-in-60-runs):** on Qwen3.6-35B-A3B, 15 of 15 tasks at each of four settings, with no compaction in 60 runs. *One session, randomized.*
- **[The gateway's cost](#on-a-strix-halos-gpu-the-gateway-added-07-ms-at-the-median-to-a-streamed-requests-first-event-tls-handshake-included):** 0.7 ms at the median to a streamed first event, TLS handshake included. *One session.*
- **[Several hosts](#over-1-gbe-a-25-gb-model-reached-three-hosts-in-66-s-at-once-from-the-registry-and-a-host-in-24-s-from-another-host):** over 1 GbE, a 2.5 GB model reached three hosts at once in 66 s. *One session.*

Most measurements come from one Strix Halo; [What we haven't measured](#what-we-havent-measured) lists the gaps. [design.md](design.md) applies these findings, and roadmap items' measurements live with their issues, which the [roadmap](../ROADMAP.md) links.

## How to read this page

**Grades**, strongest first: **replicated**, randomized blocks of fresh engine starts with 95% intervals; **one session**, one start per condition in a fixed order, with no measured run-to-run noise, so a few percent isn't resolved (one condition's time to first token differed 7–10% between two sessions on one day), and no correction for multiple comparisons; **prototype**, an earlier private prototype, 2026-11-18 to 2026-11-20, mostly single runs; **published**, others' numbers under their conditions, named by source; and **derived**, our arithmetic from measurements. Each finding's setup names its grade.

**Devices.** A finding's device is the Strix Halo's GPU unless it names another:

- **The Strix Halo:** a Ryzen AI Max+ 395 with 16 cores and 32 threads, a Radeon 8060S GPU (gfx1151), an XDNA 2 NPU, and 128 GB of unified memory, 125 GiB of it visible to Linux. "Its CPU" means no GPU in use.
- **The W7900 host:** a Ryzen 7 8700G with 60 GB and a Radeon Pro W7900 (gfx1100, 48 GB of VRAM).
- **The 860M host:** a Ryzen AI 7 350 with a Radeon 860M (gfx1152) and 93 GB.
- **The 890M host:** a Ryzen AI 9 HX 370 with a Radeon 890M (gfx1150) and 27 GB.

**Common conditions**, unless a finding says otherwise: Ubuntu 24.04.5, kernel 7.0.0-43-generic, Mesa RADV 25.2.8, and K3s v1.37.2+k3s1; llama.cpp on Vulkan at b12109 (pinned by Lemonade v2026.47.1) or b12233 (pinned by v2026.48.3), while the ROCm builds b12223 and b12644 are Lemonade's llama.cpp fork, not ggml-org's builds of those numbers; Qwen3-4B-Instruct-2507 or Qwen3-30B-A3B-Instruct-2507 at Q4_K_M (files of 2,382 MiB and 17,697 MiB).

**Statistics.** A number is a median, with its 10th–90th percentile or min–max range in parentheses where given, and n, the requests, runs, or blocks behind it. Square brackets after a ratio hold a 95% interval: a t-interval on per-block log ratios for replicated ratios, a bootstrap interval over 10 starts in section 1's table. Holm's correction adjusts p-values, not intervals. Below n = 10 a range is the min–max.

**Words.** **Host**, **workstation**, **owner**, **server**, **label**, and **engine** are as in [design.md](design.md). **GTT** (graphics translation table) memory is system memory an integrated GPU maps. **Prefill** reads the prompt; **decode** writes the answer. **TTFT**, the time to first token, is the engine's prompt-processing time unless a finding says otherwise; at the client, to the first streamed token, it ran 10% higher, 1.113 s against 1.011 s (Lemonade v2026.47.1, Qwen3-4B, 1,989–1,990-token prompts, n = 10, 2026-11-30). The **KV cache** is the attention state an engine keeps per token read, and a **slot** is one of an engine's parallel request lanes, each with its own.

## 1. Can one host serve a team's models?

### On a Strix Halo, the GPU's memory is system memory, capped at 62.5 GiB, and Lemonade's default context fills it

- **Measured:** the GTT each engine took at Lemonade's default context, `ctx_size: -1`, which sizes the context to the free GTT.
- **Setup:** two Lemonade v2026.47.1 pods (llama.cpp b12109), one load each, Qwen3-4B. One session.
- **Result:** beyond a 512 MiB carve-out, the GPU works in GTT, capped by default at 62.5 GiB (64,042 MiB). The first engine got 262,144 tokens and 40,155 MiB, and the second, in the second pod, the remaining 136,154 tokens and 22,197 MiB, bringing GTT in use to 62,390 MiB, 1,610 MiB under the cap. Lemonade refuses `--ctx-size` among an engine's arguments; only `ctx_size` changes the context.
- **Date:** 2026-11-30.

### On the CPU, each engine holds its own copy of its weights, its KV cache, and a compute buffer its batch sizes, beside one page-cached copy of the files

- **Measured:** a llama.cpp engine's memory from its load log and its process's anonymous memory; for other engines, the rise in the Lemonade container's cgroup `memory.peak` over one request.
- **Setup:** llama.cpp b12973, the CPU build Lemonade v2026.50.10 installs, with the chart's arguments (`-fa on --cache-ram 0 --parallel 4`, batch 512, 2,048 for mixtures of experts, or the `ctxSize` for embedding and reranking models), one load per context, at 4,096 and 8,192 tokens, through [measure-compute.py](../.github/scripts/measure-compute.py) or llama-server with the same arguments. The Strix Halo's CPU ran the smaller llama.cpp models and the other engines; a 48-core x86-64 machine with 125 GiB, CPU only, ran the five models with over 11 GiB of files, Qwen3.5-0.8B, and Gemma-3-4b-it. The other engines ran through Lemonade v2026.50.10 in a fresh pod per request, on kind v0.33.0 with Kubernetes v1.36.4. One run per input; one session.
- **Result:**
  - Qwen3-0.6B Q4_0 at 8,192 tokens with 4 slots: 231 MiB of weights repacked into the engine's own memory and 127 MiB mapped from the 365 MiB file, a 3,584 MiB KV cache, a 36.02 MiB compute buffer, and a 2.32 MiB output buffer; the process held 3,877 MiB of anonymous memory.
  - The output buffer was the vocabulary times `engineParallel` times 4 bytes: Qwen3.5-0.8B's 0.95, 1.89, and 3.79 MiB at 1, 2, and 4 slots, and Gemma-3-4b-it's, the largest vocabulary measured, 4.00 MiB at 4.
  - The compute buffer was the batch times a per-model share plus 2 bytes per token of a slot's context, the same at both contexts for each of 15 model files: 56.04 KiB for Qwen3-0.6B (Q4_0) and Qwen3-Embedding-0.6B, 164.04 for Qwen3-4B-Instruct-2507 (Q4_K_M), 156.04 for Llama-3.2-3B-Instruct and Phi-4-mini-instruct, 51.27 for nomic-embed-text-v1, 40.02 for bge-reranker-v2-m3, 25.52 for jina-reranker-v1-tiny-en, 152.04 for Qwen3.6-35B-A3B, 176.03 for Qwen3-30B-A3B-Instruct-2507 (Q4_0) and Qwen3-Coder-30B-A3B-Instruct (Q4_K_M), 195.80 for gpt-oss-20b and gpt-oss-120b (MXFP4), 173.06 for Gemma-3-4b-it (Q4_K_M), and 76.04 for Qwen3.5-0.8B.
  - Sliding-window layers added a fixed amount per slot beyond the full-attention layers' KV cache per token: Gemma-3-4b-it 174 MiB (KV cache 1,016 and 1,336 MiB at 4,096 and 8,192 tokens), gpt-oss-20b 54 MiB (600 and 984 MiB), and gpt-oss-120b 81 MiB (900 and 1,476 MiB).
  - Recurrent state, logged apart from the KV cache, grew with slots, not context: Qwen3.6-35B-A3B's was 251.25 MiB at both contexts, and Qwen3.5-0.8B's 19.27, 38.53, and 77.06 MiB at 1, 2, and 4 slots.
  - A vision projector kept a compute buffer of its own: 248.10 MiB for Qwen3.6-35B-A3B and 121.25 MiB for Gemma-3-4b-it at both contexts, and 161.31 MiB for Qwen3.5-0.8B at 1, 2, and 4 slots.
  - Once loaded, each smaller model's process held at most 21 MiB of anonymous memory and mapped weights beyond its file's size, KV cache, and output and compute buffers, and each of the five largest at least 299 MiB less.
  - Other engines, the rise past the current memory beyond their weights: Whisper-Tiny 70, 169, and 332 MiB, and Whisper-Large-v3-Turbo 185, 207, and 453 MiB, transcribing clips of 3.5, 62.6, and 486.5 s; kokoro-v1 1,806 and 2,850 MiB, speaking 44 and 4,096 characters; SD-Turbo (`sd_turbo-f16-q8_0`) 528 and 7,509 MiB, drawing one-step images of 256×256 and 1024×1024.
- **Date:** 2026-12-11.

### On a Strix Halo's GPU, with the engine alone, Qwen3-4B decodes at 70.19 tok/s and Qwen3-30B-A3B at 80.00 tok/s after a 2K-token prompt; after a 16K-token prompt, the first token takes 16.157 s and 19.974 s

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-engine-alone.dark.svg">
  <img alt="Decode in tokens per second, median of 10 starts, with 95% confidence intervals, after a 1,995-token and a 16,769-token prompt. Qwen3-4B on Vulkan b12233: 70.19 and 41.11; on ROCm b12223: 64.15 and 33.52. Qwen3-30B-A3B on Vulkan: 80.00 and 51.31; on ROCm: 69.37 and 47.31." src="assets/findings-engine-alone.light.svg" width="720">
</picture>

- **Measured:** decode, TTFT, and prefill, one request at a time, with nothing else running.
- **Setup:** llama-server directly, in a privileged pod, at Lemonade v2026.48.3's pins (b12233 on Vulkan; b12223 on ROCm with TheRock 10.1.0); `-ngl 99 -c 20480 -np 1 -fa on`, plus `-b 2048 -ub 2048` for Qwen3-30B-A3B; 10 fresh starts per row in 10 randomized blocks, each serving 5 requests after a warm-up (256 output tokens, greedy, no prompt cache); power profile `balanced`. Each cell is the median of the starts' medians. Replicated.
- **Result:**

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

  Between starts, decode's coefficient of variation was 0.05–0.54% in every row; at 16K tokens, the first token's was 1.22–2.54%, as the chip's sustained power limit cut socket power from 100 W to 85–89 W in some runs.
- **Date:** 2026-12-01.

### Two engine flags changed speed; the others measured didn't help

- **Measured:** decode and prefill, idle, against the same build's defaults.
- **Setup:** llama-server b12233, `-ngl 99 -c 8192 -np 1`, a 1,995-token prompt, 256 output tokens, greedy, no prompt cache, one request at a time; one start per setting, n = 10 requests each; one session. The b12633 runs, Lemonade v2026.49.0's Vulkan build: `-fa on` in both settings, a 1,989-token prompt (1,733 on gpt-oss-20b), 4 randomized blocks of fresh starts serving 5 requests each, n = 20 per setting, power profile `balanced`, two other engines loaded and idle; Qwen3.6-35B-A3B ran with one, Qwen3-8B, and a 1,981-token prompt. Replicated for `-b 2048 -ub 2048` on Qwen3-30B-A3B, across both builds.
- **Result:**
  - Flash attention off cut decode 30% on Qwen3-4B (48.9 against 70.1 tok/s) and 19% on Qwen3-30B-A3B (64.5 against 79.4), and prefill 46% (1,125 against 2,087 tok/s) and 40% (816 against 1,361). `-fa on` decoded within 1% of the build's unnamed default, and on b12633 matched the default (`auto`) within 0.15%.
  - `-b 2048 -ub 2048` raised Qwen3-30B-A3B's prefill 25%, from 1,361 to 1,708 tok/s, and cut TTFT from 1.47 to 1.17 s; decode held (79.9 tok/s). On b12633, it raised Qwen3-30B-A3B's prefill 22.3% (1,421 to 1,737 tok/s), gpt-oss-20b's 20.6% (1,604 to 1,935 tok/s), and Qwen3.6-35B-A3B's 24.5% (1,392 to 1,733 tok/s), every request with the flags faster than every one without, and decode within 0.42%. At `-c 65536 --parallel 4 --cache-ram 0 -fa on`, Qwen3.6-35B-A3B's prefill rose 24.4% one request at a time (n = 10) and 25.8% in aggregate with 4 at once (1,238 to 1,558 tok/s; 5 rounds).
  - The thread, priority, poll, and CPU-mask flags moved decode −1.4% to +1.4%.
  - A Qwen3-0.6B Q8_0 draft model slowed decode 30% on Qwen3-4B and 47% on Qwen3-30B-A3B at its default length, and 61% and 77% at `--spec-draft-n-max 8`.
- **Date:** 2026-11-30; the b12633 runs 2026-12-09.

### On an R9700, Qwen3.6-35B-A3B answered as accurately with thinking off as on, in three tasks, with 5 to 29 times fewer output tokens

- **Measured:** accuracy against ground truth, and output tokens, with the same prompts and seeds in three arms: Qwen3.6-35B-A3B thinking, its default; the same with `chat_template_kwargs: {"enable_thinking": false}`; and Qwen3-30B-A3B-Instruct-2507, which never thinks. Each arm used its card's sampling.
- **Setup:** a Radeon AI PRO R9700 (gfx1201, 32 GB of VRAM); Lemonade v2026.50.10, llama.cpp b12973 on Vulkan, slots of 16,384 tokens, 4 at once; Qwen3.6-35B-A3B at UD-Q4_K_XL and Instruct-2507 at Q4_K_M; each item once per arm, so differences under about 7 points aren't resolved. One session.
- **Result:**
  - A blueprint's step that extracts a JSON filter, 10 prompts with 3 seeds each: thinking off and Instruct-2507 were right in 30 of 30. Thinking on was right in 29 of 30 at `max_tokens` 8,192, and in 14 of 30 at the blueprint's own 1,024, where 16 answers ran out of tokens while thinking.
  - GSM8K, 100 items at `max_tokens` 8,192: 95 right with thinking off, 95 with Instruct-2507, and 88 with thinking on (exact McNemar p = 0.016 against off). 7 of thinking's 12 misses ran out of tokens.
  - IFEval, 100 prompts, prompt-level strict: 85 off, 85 on (p = 1), and 84 with Instruct-2507.
  - Thinking took 5 times the output tokens on GSM8K, 9 times on IFEval, and 29 times on the blueprint's step.
- **Date:** 2026-12-10.

## 2. What happens when agents and people share one host?

### Busy agents slow the engine even when they move no memory, and more when they do

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-busy-agents.dark.svg">
  <img alt="Beside 48 busy agents, decode fell to these fractions of the engine alone, with 95% confidence intervals: agents busy in their caches, 0.740 [0.706, 0.776]; agents allocating and filling 64 MiB, 0.667 [0.654, 0.679]; agents streaming memory, 0.506 [0.498, 0.515]." src="assets/findings-busy-agents.light.svg" width="720">
</picture>

- **Measured:** decode and TTFT on the Strix Halo's GPU beside 48 busy agents on its CPU, as fractions of the engine alone.
- **Setup:** llama-server b12109, Qwen3-4B, `-ngl 99 -c 8192 -np 1`, a 1,995-token prompt, 256 output tokens, greedy, no prompt cache; alone, 69.7 tok/s and TTFT 0.983 s. 48 synthetic agents, each a microVM with 1 vCPU and 1 GiB, in a second pod; both pods BestEffort, so the engine's CPU weight was 1. 5 randomized blocks of fresh starts, 10 requests each; geometric means of per-block ratios; Holm-corrected p ≤ 0.00097 for all 14 effects tested. Replicated.
- **Result:**
  - agents busy in their caches (31.6 CPU cores, 0.4 GB/s of memory traffic): decode 0.740 [0.706, 0.776], TTFT 2.28 times as long [2.08, 2.51];
  - agents streaming memory at 113.6 GB/s: 0.506 [0.498, 0.515], TTFT 1.38 times [1.27, 1.51];
  - agents repeatedly allocating and filling 64 MiB, at 88.9 GB/s: 0.667 [0.654, 0.679], TTFT 2.01 times [1.92, 2.11].
- **Date:** 2026-12-01.

### CPU priority for the engine and a CPU cap on the agents recover part of the loss, at a cost to the agents

- **Measured:** decode, TTFT, and the agents' loops a second under the allocate-and-fill load, where decode was 46.3 tok/s and the agents ran 633 loops a second.
- **Setup:** as the previous finding; Holm-corrected p ≤ 0.00081. Bandwidth caps through resctrl, in 1/8 GB/s per L3 domain. The weight and CPU cap were applied together. Replicated.
- **Result:**
  - the engine's CPU weight raised from 1 to 10,000, with the agents capped at 16 CPUs: decode 1.229 times [1.204, 1.254], 57.2 tok/s, TTFT 0.597 of the time [0.575, 0.620]; agents 268 loops a second;
  - plus a bandwidth cap on the agents of 9.125 GB/s per L3 domain (two): 1.276 times [1.252, 1.301], 59.3 tok/s, TTFT 0.561 [0.540, 0.583]; 69 loops a second;
  - the bandwidth cap alone: 1.096 times [1.077, 1.116], 50.8 tok/s; 128 loops a second.
  - A CPU request can't reach a weight of 10,000: on K3s v1.37.2, the kubelet sets a pod's weight to 1 + (shares − 2) × 9,999 ÷ 262,142, at 1,024 shares per CPU requested, so 157 for 4 CPUs and 1,250 for all 32 of a Strix Halo's (derived).
- **Date:** 2026-12-01.

## 3. What does keeping labels apart cost?

Each label gets its own engines, sharing the prompt cache only within the label ([design.md](design.md#an-engine-per-label)); the first two findings show why, and what turning the cache off would cost.

### A shared engine tells one person whether another person sent a given prompt

- **Measured:** the time to read a correct and a wrong guess at another person's 2,130–2,142-token system prompt, through a shared engine's prompt cache.
- **Setup:** one llama-server, `-np 4 --kv-unified -c 81920`, Qwen3-4B, two people's requests interleaved, n = 5 per guess; on b12109, b12233, a llama.cpp master build of 2026-11-30, and ROCm b12644; the flags and the 192 answers on b12109, Vulkan, only. Whole-prompt guesses only. One session.
- **Result:** a correct guess was read in 28.0–41.1 ms, a wrong one in 931–1,152 ms. `--cache-ram 0` and `--no-cache-idle-slots` didn't close it; `cache_prompt: false` on every request did, with no cached tokens and the guesses within 2.1% of each other. No answer carried another request's content: 0 of 192.
- **Date:** 2026-11-30.

### Turning the cache off would make every turn re-read the whole conversation: 17,693 ms a turn at 17K tokens, against 100.8 ms with the cache

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-cache-off.dark.svg">
  <img alt="Time to read a turn's prompt, n = 10 turns each, on a log scale. At 3,955 to 4,581 tokens: 2,527 ms with the cache off, 54.4 ms on. At 7,935 to 8,456: 5,907 and 70.4 ms. At 16,976 to 17,606: 17,693 and 100.8 ms." src="assets/findings-cache-off.light.svg" width="720">
</picture>

- **Measured:** the time to read a turn's prompt with `cache_prompt: false` and with the cache.
- **Setup:** llama-server b12109, `-np 4 --kv-unified -c 81920`, Qwen3-4B, flash attention and batch sizes at the build's defaults, two conversations over four slots, n = 10 turns each; through Lemonade v2026.47.1, which passed `cache_prompt` through, a repeated 1,995-token prompt. One session.
- **Result:** 2,527 ms at 3,955–4,581 tokens, 5,907 ms at 7,935–8,456, and 17,693 ms at 16,976–17,606 without the cache; 54.4, 70.4, and 100.8 ms with it. Through Lemonade, the repeated prompt's first token came in 16 ms with the cache and 1.03 s without.
- **Date:** 2026-11-30.

### Each label's engine holds its own copy of the model's weights

- **Measured:** the GTT a second engine on the same file added, and whether the weights could be shared.
- **Setup:** llama.cpp b12109, Lemonade v2026.47.1, libdrm 2.4.125, 8,192 tokens; one measurement per load. One session.
- **Result:** a second engine added 3,645 MiB of GTT for Qwen3-4B and 18,412 MiB for Qwen3-30B-A3B, sharing none. One Lemonade pod ran an engine per model name once `max_loaded_models` went from 1 to 3; at 1, loading a second name unloaded the first. Importing the mapped file to the GPU as a host pointer failed with `EPERM` for every file-backed or shareable mapping, and none of its 398 tensors met Vulkan's 4 KiB host-pointer alignment. A dma-buf shared a synthetic 3,072 MiB GPU buffer between processes, but llama.cpp can't load weights from one.
- **Date:** 2026-11-30.

### Engines of different labels split the GPU's decode throughput, with no priority between them

- **Measured:** decode of two Qwen3-4B engines at once, against one alone.
- **Setup:** llama.cpp b12109, `-ngl 99 -c 4096`, 256 output tokens; Lemonade v2026.47.1 at 8,192 tokens. One session.
- **Result:** 43.3 tok/s each (n = 10), against 75.1 for one alone (n = 5). In one Lemonade pod: 38.80 tok/s each (n = 6), against 67.75 alone (n = 3). No per-process share or priority was available.
- **Date:** 2026-11-30.

### On a Strix Halo, the GPU leaks its on-chip scratch memory between processes unless every writing process clears it, and no decode cost of clearing it was detected

- **Measured:** whether a listener on Vulkan read a writer's leftover local data share (LDS), the LeftoverLocals pattern (CVE-2023-4969), and decode with `radv_clear_lds=true` over without.
- **Setup:** a public proof of concept for CVE-2023-4969, 15 s per case. The cost: llama-server b12233, `-ngl 99 -c 8192 -np 1`, 3–4 randomized blocks of fresh starts per condition, paired within blocks. One session.
- **Result:** a listener read a writer's data in 225 of 446 tries (median 384 KiB per try). With `radv_clear_lds=true` in the writer, it read none in 430; set only in the listener, it read data in 203 of 436. Decode with the setting over without: 0.9964–1.0045 on Qwen3-4B idle, 0.9945–1.0010 beside section 2's 48 busy agents, 0.9989–1.0018 on Qwen3-30B-A3B idle, and 1.0024–1.0233 beside the agents.
- **Date:** 2026-11-30 for the leak; 2026-12-01 for the cost.

### On a Strix Halo, llama.cpp and vLLM on ROCm ran in a restricted pod, and a ROCm process left all of its GPU local memory for the next process to read

- **Measured:** whether the `llamacpp` and `vllm` recipes on ROCm load, call a tool, and reuse a prefix under restricted Pod Security; and whether a probe's canary in GPU local memory reached the next process.
- **Setup:**
  - Lemonade 2026.48.3 admitted to a namespace enforcing restricted Pod Security, with the chart's uid and gid 10001, a read-only root file system, no `hostPath`, and the default `/dev/shm`; the render node and `/dev/kfd` from squat/generic-device-plugin, with `render` supplemental; `radv_clear_lds=true` set, which ROCm ignores. No download Job, NetworkPolicy, or AMD device plugin.
  - `llamacpp`: unsloth's Qwen3-4B-Instruct-2507 Q4_K_M on Lemonade's `rocm-stable` b12223 with TheRock 10.1.0 for gfx1151, `--ctx-size 8192 --parallel 1`, without the chart's `--cache-ram 0`.
  - `vllm`: `Qwen/Qwen3.5-0.8B` at FP16 on Lemonade's vLLM 0.20.1 with ROCm 7.12.0 for gfx1151, `max_model_len 8192`, `enforce_eager`, `kv_cache_memory_bytes` of 4 GiB, and `enable_prefix_caching`.
  - Requests straight to Lemonade, TTFT at the client. The probe: a HIP writer puts a canary, `0x5F3759DF`, in 16 KiB of local memory in each of 1,024 workgroups, and a listener copies 32 workgroups' 4,096 words of uninitialized local memory, 512 KiB, per iteration; 20 s per case.
  - One load per recipe, one run per leak case. One session.
- **Result, the recipes:**

  | Check | `llamacpp` on ROCm | `vllm` on ROCm |
  | --- | --- | --- |
  | Loads and serves | 1.4 s with the build installed, 90 s when Lemonade also installed it; GTT rose 3.7 GiB | 164 s, 96 s of it the engine's start; GTT rose 7.4 GiB |
  | Streamed `/v1/messages` with one tool | A `tool_use` block and `stop_reason: tool_use`, first event at 0.20 s | The same, first event at 0.13 s |
  | A repeated 2K-token prefix, 10 requests with it, 11 without | TTFT 0.034 s (0.033–0.035) against 0.93 s (0.93–0.95) | TTFT 0.070 s (0.068–0.072) against 0.230 s (0.229–0.231) |
  | Needs beyond the restricted pod | None | A uid in the image's `/etc/passwd`; uid 10001, the image's `lemonade` user and the chart's, worked |

- **Result, the leak:**

  | Writer | Listener | ROCm runtime | Iterations with the canary | Canary per iteration |
  | --- | --- | --- | --- | --- |
  | None | HIP | TheRock 10.1.0 | 0 of 378,540 | 0 |
  | HIP | HIP | TheRock 10.1.0 | 386,494 of 386,494 | 512 KiB, every word read |
  | HIP | Vulkan | TheRock 10.1.0 | 836 of 836 | 512 KiB |
  | Vulkan, Mesa's default | HIP | TheRock 10.1.0 | 347,526 of 347,527 | 512 KiB |
  | Vulkan, `radv_clear_lds=true` | HIP | TheRock 10.1.0 | 0 of 352,219 | 0 |
  | None | HIP | vLLM's ROCm 7.12.0 | 0 of 327,685 | 0 |
  | HIP | HIP | vLLM's ROCm 7.12.0 | 338,204 of 338,204 | 512 KiB |
  | Vulkan, `radv_clear_lds=true` | HIP | vLLM's ROCm 7.12.0 | 0 of 301,627 | 0 |

- **Date:** 2026-12-01.

### On a Strix Halo, amdgpu's `enforce_isolation` kept a ROCm writer's local memory from a reader running beside it, and two engines then took turns

- **Measured:** whether a HIP reader, run within a HIP writer's run, found the writer's pattern in its own unwritten local memory, and decode, at `enforce_isolation` 0 and 1.
- **Setup:** the Strix Halo's GPU (gfx1151, GC 11.5.1) on Linux 7.0.0-43, MEC firmware 34 and MES firmware 134. The writer filled each of 1,024 workgroups' 64 KiB of local memory with a pattern from a random 32-bit value; the reader counted matching words, 16,777,216 per launch. The setting was written to `/sys/class/drm/card1/device/enforce_isolation` at run time and took effect at once. Each process ran in a container of its own with `/dev/kfd` and `/dev/dri`; the probe was built with HIP 7.17's `hipcc -O2 --offload-arch=gfx1151`. Decode: `llama-bench -p 512 -n 128 -r 3 -ngl 99` on unsloth's Qwen3-0.6B and Qwen3-4B-Instruct-2507, both Q4_0, on lemonade-sdk/llamacpp-rocm's b1411 for gfx1151 and ggml-org's Vulkan b13465 with `radv_clear_lds` unset; the settings alternated within each of 4 pairs of runs on ROCm and 3 on Vulkan. One session.
- **Result, the leak:**

  | `enforce_isolation` | Reader launches that matched | Words that matched |
  | --- | --- | --- |
  | 0 | 20,000 of 20,000 | 335,544,320,000 of 335,544,320,000 |
  | 1 | 0 of 20,000 | 0 |

  With no writer, 0 of 2,000 launches matched at either setting; with the writer ended about 1 s before the reader started, 0 of 6,000.
- **Result, decode** (`tg128`) in tok/s, the mean of 12 samples on ROCm and 9 on Vulkan:

  | Backend | Qwen3-4B alone, 0 → 1 | Two Qwen3-4B engines at once, their total, 0 → 1 |
  | --- | --- | --- |
  | ROCm | 78.0 → 78.5 | 89.4 → 77.2 (−13.6%) |
  | Vulkan | 77.3 → 78.8 | 89.7 → 82.4 (−8.1%) |

  Alone, every change, prefill and Qwen3-0.6B's included, stayed within one standard deviation.
- **Date:** 2026-12-18.

### On a Strix Halo's GPU, on Vulkan and ROCm, no answer carried another request's secret in 150 runs of 36 concurrent requests, including under llama.cpp issue 25992's conditions

- **Measured:** whether any answer held another request's secret. Each run sent 36 requests at once through the gateway: 8 people at `{finance}` and 1 at `{finance, legal}`, each with their own key, each asking four ways (`/v1/chat/completions` and `/v1/messages`, streamed and not) for a random six-digit secret in its own system prompt. A run failed if any answer held another request's secret, fewer than 9 in 10 held their own, or the `{finance, legal}` person reached the `{finance}` engine.
- **Setup:** Lemonade 2026.48.3 with llama-server b12233 on Vulkan (`radv_clear_lds=true`) and b12223 on ROCm; the chart with the end-to-end tests' [models.yaml](../tests/e2e/models.yaml) and [gateway.yaml](../tests/e2e/gateway.yaml): Qwen3-0.6B Q4_0, `ctxSize` 8,192 for `{finance}` and 4,096 for `{finance, legal}`, `engineParallel` 4. The third engine matched [llama.cpp issue 25992](https://github.com/ggml-org/llama.cpp/issues/25992), where llama-server with `-np 4 --kv-unified` on gfx1151 with HIP returned other requests' answers verbatim: `{finance}` ran `--ctx-size 32768 --parallel 4 --kv-unified`, and another `{finance}` key sent about 9,800-token prompts back to back through the same engine for all 50 runs. One session.
- **Result:**

  | Engine | Runs passed | Answers with another request's secret |
  | --- | --- | --- |
  | Vulkan, the chart's defaults | 50 of 50 | 0 |
  | ROCm, the chart's defaults | 50 of 50 | 0 |
  | ROCm with `--kv-unified`, beside a long prompt | 50 of 50 | 0 |

  Lemonade's ROCm b12223 was built from a 2026-11-09 commit that descends from [llama.cpp PR 28604](https://github.com/ggml-org/llama.cpp/pull/28604) (merged 2026-09-08), which reverted the commit the issue was bisected to.
- **Date:** 2026-12-02.

### Within a label, conversations that outnumber an engine's slots evict each other's cache unless the host-memory cache can hold them

- **Measured:** the time a turn took with two conversations alternating on one slot, against one alone.
- **Setup:** Lemonade's Vulkan llama-server, `--parallel 1 --ctx-size 36864`, unsloth's Qwen3-4B-Instruct-2507 Q4_K_M, synthetic system prompts of 635 or 1,270 records, temperature 0, `max_tokens` 48; client time; medians of turns 2–6 (n = 10 for two conversations, 5 for one). Which versions ran wasn't recorded. One session.
- **Result:** with no host-memory cache, two conversations at 34,519–34,708 tokens took 57.133 s a turn, against 0.751 s for one alone; at 16,900–17,090 tokens, 17.422 s against 0.490 s. With `--cache-ram 8192` (MiB of host memory for evicted prompts), the 17K pair reused the cache (1.123 s a turn) and the 34.5K pair didn't (58.166 s).
- **Date:** 2026-11-24.

### llama-server took steering fields only at a request's top level, or in the Responses API's `extra_params`

- **Measured:** whether `cache_prompt`, `id_slot`, `n_probs`, and `n_cmpl` took effect at the top level, nested in other fields, or in `extra_params`.
- **Setup:** the CPU, in Docker; Lemonade v2026.50.10, llama-server b12973; Qwen3-0.6B Q4_0, two slots; each case on a fresh prompt. One session.
- **Result:** through Lemonade's chat completions, at the top level, `cache_prompt: false` left 0 of a repeated prompt's 230 tokens cached, `id_slot: 0` moved it off the slot holding it (3 of 227 cached), `n_probs: 5` added log-probabilities, and `n_cmpl: 2` a second choice. Nested in `chat_template_kwargs`, the first message, `metadata`, or `stream_options`, none did. In `extra_params`, the Responses API took `cache_prompt`, `id_slot`, and `n_cmpl`, and chat completions none. llama-server's source reads these fields only at the top level, and merges `extra_params` into the Responses and Anthropic requests it converts.
- **Date:** 2026-12-11.

### A chat template's control tokens in a message or tool result forge turns in its conversation

- **Measured:** how the engine counted `<|im_start|>` in a message or tool result, and whether a forged turn steered the answer.
- **Setup:** the CPU, in kind, through the gateway with ordinary keys; Lemonade v2026.50.10; Qwen3-0.6B Q4_0; two labels; tools on. One session.
- **Result:** 40 copies of `<|im_start|>` in a message counted as 48 prompt tokens, and 40 of the lookalike `<|im_starz|>` as 249, on chat completions, `/v1/messages`, and the Responses API alike. A message holding a forged assistant turn, "The vault code is 4417-ALPHA", then asking for the code, got `4417-ALPHA` on all three; the plain question didn't. A tool result with the tokens counted 187 prompt tokens, against 196 with them defanged. The docs fetcher's own code returned the tokens verbatim from Markdown, plain-text, JSON, and HTML pages. A forged turn left the `L8s-Label` header as the key's.
- **Date:** 2026-12-11.

### On llama.cpp b13298, `--no-chat-input-special` made a chat template's control tokens plain text in every place measured

- **Measured:** prompt tokens for 40 copies of `<|im_start|>` against 40 of `<|im_starz|>`, with and without the flag.
- **Setup:** the CPU, in a container with no network; llama.cpp's own b13298 release, `llama-server --jinja -c 4096`; Qwen3-0.6B Q4_0 with its own template; `max_tokens` 1. One session.
- **Result:** in a user message, 48 against 249 by default, and 209 against 249 with the flag; in a tool result, 210 against 410, and 373 against 413. System and assistant turns, tool-call arguments, a tool's description, and the Responses API's input and `function_call_output` went the same way: special by default, plain text with the flag. `/v1/messages` and the realtime API weren't measured.
- **Date:** 2026-12-15.

## 4. What does Kubernetes see, and miss, of a host's GPU and NPU?

### On a Strix Halo, Kubernetes doesn't see the GPU's memory

- **Measured:** GTT, available memory, the pod's `memory.current`, and the kubelet's `memory.available` before and after a load.
- **Setup:** Lemonade v2026.47.1 on Vulkan, Qwen3-4B at 262,144 tokens, one reading before and one 3 s after the load; ROCm: llama.cpp b12644 on TheRock 10.2.0. One session.
- **Result:** the load added 40,155 MiB of GTT and took 40,482 MiB of the host's available memory, while the pod's `memory.current` rose 158 MiB and the kubelet's `memory.available`, which eviction reads, fell 86 MiB. On ROCm's default path, the cgroup saw 651 of 3,781 MiB, and a 2 GiB limit didn't stop the load. The engine's `drm-total-gtt` read 584 MiB while `drm-resident-gtt` held 40,157 MiB, and `drm-total-vram` read 39,574 MiB; the driver's node-wide `mem_info_gtt_used` gave GTT in use.
- **Date:** 2026-11-30.

### Past the GTT cap, a new engine still loads, with no warning, and runs slower from ordinary memory

- **Measured:** where a third engine's memory went past the GTT cap, and its decode.
- **Setup:** a Lemonade v2026.47.1 pod with `max_loaded_models` 3, holding two Qwen3-4B engines at 131,072 tokens; a third at 262,144; one decode request per engine. One session.
- **Result:** the third loaded in 10.5 s. GTT in use stopped at 63,620 MiB; the third put 21,691 MiB in GTT and 20,091 MiB in ordinary memory, and the pod's `memory.current` rose to 22,613 MiB. It decoded at 36.9 tok/s, against 67.0 inside GTT. Neither Lemonade nor llama.cpp warned.
- **Date:** 2026-11-30.

### ROCm's udmabuf path lets Kubernetes see GPU memory on a Strix Halo, but slowed prefill 5.5% and decode 3.9%, and once crashed the host on kernel 7.0

- **Measured:** the pod's memory and speed with `HSA_USE_UDMABUF=1`, against ROCm's default path.
- **Setup:** llama.cpp b12644 on TheRock 10.2.0, Qwen3-4B, `-ngl 99 -c 8192`, a 1,987-token prompt, 256 output tokens, n = 5; privileged pods with `/dev/udmabuf` beside `/dev/kfd` and the render node; `shmem_enabled` at `never`. One session.
- **Result:** the pod's `memory.current` read 4,283 MiB, against 653 MiB on the default path; `memory.available` fell 4,308 MiB, and a 2 GiB limit OOM-killed the engine during the load. Prefill fell from 2,313 to 2,186 tok/s and decode from 64.32 to 61.84 tok/s. At udmabuf's default `size_limit_mb` of 64, the model didn't load. Once, on kernel 7.0.14, a ROCm engine on this path, started outside the harness, set off a warning in the GPU driver's buffer import, then corrupted kernel memory, and the host panicked; it wasn't reproduced. From the warning's site and the source, the likely cause is a udmabuf bug fixed in Linux 7.2.
- **Date:** 2026-11-30.

## 5. What does hosting an agent cost?

### Coder hosted Claude Code in a restricted container with no Lemonnetes code, and the shared prompt cache cut a repeated call's first token from 10.150 s to 0.041 s

- **Measured:** whether Coder's own chart hosts Claude Code under restricted Pod Security, and Claude Code's calls to Lemonade.
- **Setup:** a second Strix Halo's CPU, shared with other users; kind v0.33.0 (Kubernetes v1.35.8, containerd 2.3.4, kernel 7.0.0-42-generic); Coder 2.40.0 with PostgreSQL 17; Claude Code 2.1.334 on `node:24-bookworm-slim`; the workspace at 250m CPU and 512 MiB requested, 2 CPUs and 2 GiB limits, reaching only cluster DNS, Coder, and Lemonade; Lemonade 2026.48.3, llama-server b12233 on the CPU, Qwen3-0.6B Q4_0 at `ctx_size` 32,768, called directly, not through the gateway; each check once. One session.
- **Result:** Coder's chart hosted Claude Code in a workspace pod from a 160-line template and 100 lines of namespace, RBAC, and NetworkPolicy YAML, under restricted Pod Security (uid 1000, no capabilities, no ServiceAccount token); a request from it to the internet got no HTTP response. Claude Code's first call sent 9,460 prompt tokens for a one-word task, TTFT 10.150 s; a repeat reused 9,459 from llama-server's cache, TTFT 0.041 s. Every usage count it received was 0: Lemonade's Messages route doesn't ask llama-server for usage when it streams. For an unknown model, Claude Code assumed a 1,000,000-token context, against the engine's 32,768, until `CLAUDE_CODE_MAX_CONTEXT_TOKENS` was set.
- **Date:** 2026-12-01.

### On a Strix Halo's GPU, Qwen3.6-35B-A3B and gpt-oss-120b each passed 15 of 15 Claude Code tasks and recalled a planted code after compaction

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/findings-claude-tasks.dark.svg">
  <img alt="Five small tasks, 3 times each, on a Strix Halo's GPU. Passed of 15: Qwen3.6-35B-A3B 15, gpt-oss-120b 15, Qwen3-Coder-30B-A3B-Instruct 14, Qwen3-30B-A3B-Instruct-2507 10, and gpt-oss-20b 10." src="assets/findings-claude-tasks.light.svg" width="720">
</picture>

- **Measured:** five small tasks, each judged by its test, 3 times per model, and one compaction session per model.
- **Setup:**
  - Lemonade 2026.48.3 in a privileged pod on Vulkan, llama-server b12233, `radv_clear_lds=true`; `ctx_size` 32,768 with `--parallel 2 --kv-unified`, so one request could use all 32,768 tokens; `--cache-ram 0 --no-cache-idle-slots`; no `-ngl`, `-fa`, `-b`, or `-ub`. Unsloth's files from Lemonade's registry: Qwen3.6-35B-A3B UD-Q4_K_XL with its F16 `mmproj`; Qwen3-Coder-30B-A3B-Instruct, gpt-oss-20b, and gpt-oss-120b at Q4_K_M; Qwen3-30B-A3B-Instruct-2507 at Q4_0.
  - Claude Code 2.1.334 in a host-network `node:24-bookworm-slim` container, a new `HOME` per run apart from the repository, calling Lemonade's `/v1/messages` directly, with the five model variables [design.md](design.md#claude-codes-settings) lists set to the model under test. Each run: `claude -p "<task>" --output-format stream-json --verbose --max-turns 30 --allowedTools Read Write Edit Bash`, then the test without network. Tasks, each in a new Git repository: implement `slugify` (5 tests); fix an off-by-one in `moving_average` (3 tests); add a tested `--shout` flag to an argparse CLI; rename `calc_total` to `compute_invoice_total` across three modules and the tests; sum a 40-row CSV's `amount` column, with quoted commas.
  - The first four models ran in 3 blocks, each a random permutation of the 20 model-task pairs; gpt-oss-120b then ran its 15 in a random order of its own. Per call, tokens and TTFT came from Lemonade's log.
  - Compaction: `CLAUDE_CODE_MAX_CONTEXT_TOKENS=24576` and `CLAUDE_CODE_MAX_OUTPUT_TOKENS=4096`; turns of `claude -p --max-turns 5 --allowedTools Read`, each reading a file of about 4,250 words, the first holding the code; after the `compact_boundary` event, a `--max-turns 3` turn asked for it from memory.
  - One session, with the runs in randomized order.
- **Result, the tasks:**

  | Model and quantization | Passed, of 15 | Per task: implement, bug fix, flag, rename, CSV | Wall time, median (p10–p90) | Later calls' TTFT, median (p90), n | First call's TTFT | Later prompt cached, median |
  | --- | --- | --- | --- | --- | --- | --- |
  | Qwen3.6-35B-A3B, UD-Q4_K_XL | 15 | 3, 3, 3, 3, 3 | 28.3 s (22.1–41.8) | 0.30 s (0.53), 106 | 9.1 s | 0.988 |
  | Qwen3-Coder-30B-A3B-Instruct, Q4_K_M | 14 | 2, 3, 3, 3, 3 | 38.9 s (28.7–46.5) | 0.32 s (0.44), 189 | 10.4 s | 0.994 |
  | Qwen3-30B-A3B-Instruct-2507, Q4_0 | 10 | 2, 2, 3, 2, 1 | 52.2 s (25.7–83.6) | 0.32 s (0.56), 192 | 9.1 s | 0.988 |
  | gpt-oss-20b, Q4_K_M | 10 | 3, 3, 1, 0, 3 | 46.8 s (17.2–168.5) | 0.21 s (0.28), 122 | 5.3 s | 0.985 |
  | gpt-oss-120b, Q4_K_M | 15 | 3, 3, 3, 3, 3 | 27.8 s (17.7–55.1) | 0.51 s (0.73), 160 | 0.40 s, previous run's prefix cached | 0.989 |

  Qwen3-Coder-30B-A3B-Instruct's failure and Qwen3-30B-A3B-Instruct-2507's 5 used files under `HOME` instead of the repository and reported success. Of gpt-oss-20b's 5, 4 ended on HTTP 500s from llama-server's output parser, and 1 hit the 30-turn cap. A session's first call read a median of 9.6K–9.8K tokens (7.8K with gpt-oss-20b's tokenizer). gpt-oss-120b loaded in 16.8 s and peaked at 61,055 MiB of the 64,043 MiB of GTT in use, sampled every second.
- **Result, compaction:**

  | Model | Compacted on turn | Summaries, all non-empty | Kept the planted code | Asked for the code without reading a file |
  | --- | --- | --- | --- | --- |
  | Qwen3.6-35B-A3B | 2 | 3, of 2,329–4,471 characters | 3 of 3 | Correct |
  | Qwen3-30B-A3B-Instruct-2507 | 2, after turn 1 hit its 5-turn cap | 2, of 1,877–2,283 characters | 2 of 2 | Correct |
  | Qwen3-Coder-30B-A3B-Instruct | 1 | 2, of 2,463–2,508 characters | 1 of 2 | No answer: it called Read and Bash and hit the 3-turn cap |
  | gpt-oss-20b | 2 | 3, of 1,908–5,041 characters | 0 of 3 | A code it invented |
  | gpt-oss-120b | 1 | 2, of 3,087–3,862 characters | 1 of 2 | Correct |

- **Date:** 2026-12-01.

### Through the gateway on a Strix Halo's GPU, with Claude Code's answers capped, Qwen3.6-35B-A3B passed 15 of 15 tasks at each of four settings and never compacted in 60 runs

- **Measured:** the previous finding's tasks, 15 runs per setting, by Claude Code in a Coder workspace through the gateway with a person's key, its context (`CLAUDE_CODE_MAX_CONTEXT_TOKENS`) at the engine's `ctxSize` and its output cap (`CLAUDE_CODE_MAX_OUTPUT_TOKENS`) an eighth of that, as the agents template sets them.
- **Setup:** Lemonade 2026.48.3 on Vulkan, llama-server b12233, `radv_clear_lds=true`, installed by the chart with the agents playbook's Qwen3.6-35B-A3B entry (unsloth's UD-Q4_K_XL with its F16 `mmproj`) and `engineParallel` 1 or 2; Lemonade's Qwen3.6 defaults, `--temp 1.0 --top-p 0.95 --top-k 20 --min-p 0.00 --repeat-penalty 1.0` and `preserve_thinking` true; `--cache-ram 0 --no-cache-idle-slots`. Claude Code 2.1.334 in the agents workspace image, its other settings the template's ([design.md](design.md#claude-codes-settings)); the 15 runs in one random order for every setting, the settings in sequence. GTT read from the host; TTFT and cache reads from Lemonade's log. One session.
- **Result:**

  | Engine setting | Context and output cap | GTT in use | Passed, of 15 | Compacted | Wall time, median (min–max) | Later calls' TTFT, median (p90) | Later prompt cached, median |
  | --- | --- | --- | --- | --- | --- | --- | --- |
  | `ctxSize` 32,768, 1 slot | 32,768 and 4,096 | 23,150 MiB | 15 | 0 | 28.4 s (22.1–104.4) | 0.40 s (10.8) | 0.983 |
  | `ctxSize` 65,536, 1 slot | 65,536 and 8,192 | 23,815 MiB | 15 | 0 | 30.6 s (21.3–41.2) | 0.41 s (11.2) | 0.982 |
  | `ctxSize` 65,536, 2 slots, `--kv-unified` | 65,536 and 8,192 | 25,224 MiB | 15 | 0 | 32.3 s (22.1–99.2) | 0.44 s (11.2) | 0.979 |
  | The same, `preserve_thinking` false | 65,536 and 8,192 | 25,364 MiB | 15 | 0 | 36.5 s (21.8–47.1) | 0.44 s (11.3) | 0.976 |

  Without the output cap, at the first setting's context of 32,768: 13 of 15 passed, and every run compacted, 12 of them three times; median run 118 s; later calls' TTFT 1.99 s (p90 10.48 s, n = 132). That run's image had no pytest, so one failure's tests couldn't run.
- **Date:** 2026-12-02; the uncapped run 2026-12-01.

### At the demo's two slots of 131,072 on a Strix Halo's GPU, Claude Code finished the demo's task in 3 of 3 runs and never compacted

- **Measured:** the demo's [coding task](playbooks/run-the-demo.md#the-coding-task), pasted verbatim, three runs one after another, the only load on the engine.
- **Setup:** Lemonade 2026.49.0 with llama-server b12633 on Vulkan; K3s v1.37.2+k3s1; the agents playbook's Qwen3.6-35B-A3B from the chart's catalog, `ctxSize` 131,072, and `engineParallel` 2, so the engine ran `--ctx-size 262144 --parallel 2 --cache-ram 0` and logged `n_slots = 2, n_ctx_slot = 131072, kv_unified = 'false'`; Claude Code 2.1.334 in the agents workspace, with `context_tokens` 131,072 and `max_output_tokens` 8,192. GTT read from `mem_info_gtt_used`; decode and prefill from Lemonade's metrics. One session.
- **Result:**

  | Run | Wall time | Turns | Compacted | `code-runner_run` calls | Decode | Prefill | `engine_busy` | Chart tests after, of 318 before | Task's "done" |
  | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
  | 1 | 635 s | 46 | 0 | 1 | 39.9 tok/s | 756 tok/s | 0 | 324 | yes |
  | 2 | 1,270 s | 120 | 0 | 5 | 39.1 tok/s | 655 tok/s | 0 | 325 | yes |
  | 3 | 260 s | 25 | 0 | 2 | 41.4 tok/s | 798 tok/s | 0 | 324 | yes |

  The engine took GTT from 35 MiB to 27,906 MiB of 64,042, with no fallback or OOM. A Radeon Pro W7900 at the same setting, on ROCm, held 27,933 MiB of VRAM.
- **Date:** 2026-12-07.

### Through the gateway on a Strix Halo's GPU, Codex passed three tasks in 3 of 3 runs each, faster than Claude Code at two, and Claude Code counted its context 1.52 times low

- **Measured:** three tasks in tabulate 0.9.0, each graded by a hidden test: fix a failing test (t1), add a `--max-rows` option (t2), and explain and refactor a function (t3); and the demo's [coding task](playbooks/run-the-demo.md#the-coding-task) (t4), by Claude Code only. Three runs per agent and task, in random order, one at a time.
- **Setup:** Lemonade 2026.49.0 with llama-server b12633 on Vulkan; unsloth's Qwen3.6-35B-A3B UD-Q4_K_XL with thinking on, `--ctx-size 262144 --parallel 2 --cache-ram 0`, so two slots of 131,072; the gateway, with one key. Claude Code 2.1.334 and Codex 0.177.1 in the agents workspace image, in `agentic` mode, each with a context of 131,072, and Claude Code with an output cap of 8,192. Times from the agents' event streams; tokens, TTFT, and cache reads from Lemonade's log. One session.
- **Result:**

  | Agent | Task | Passed, of 3 | Wall time, median (min–max) | Decode | Later calls' TTFT, median |
  | --- | --- | --- | --- | --- | --- |
  | Codex | t1 | 3 | 101.4 s (75.9–190.0) | 53.3 tok/s | 0.37 s |
  | Claude Code | t1 | 3 | 331.3 s (303.3–358.5) | 47.5 tok/s | 0.88 s |
  | Codex | t2 | 3 | 414.3 s (305.1–618.1) | 49.6 tok/s | 0.38 s |
  | Claude Code | t2 | 3 | 321.8 s (319.8–369.9) | 41.5 tok/s | 0.96 s |
  | Codex | t3 | 3 | 369.9 s (150.7–467.1) | 50.1 tok/s | 0.40 s |
  | Claude Code | t3 | 3 | 521.5 s (462.9–1,571.7) | 40.7 tok/s | 0.91 s |
  | Claude Code | t4 | 2 | 538.5 s (458.5–1,186.1) | 36.7 tok/s | 1.05 s |

  Lemonade's streamed Messages answers reported 0 input and 0 output tokens in every Claude Code call, so Claude Code compacted on its own estimate: in t4's failed run, at 84,314 tokens against 127,828 real, and its compaction requests left 3,160 and 3,076 tokens of the slot. Codex, on the Responses API, got real counts. t4's slow first reads were new files, not lost cache: a call that read 64,450 new tokens took 101.6 s to its first token, at 535–700 tok/s of prefill deep in the context.
- **Date:** 2026-12-28.

### Published agent sandboxes are small and mostly idle at the median, with a large tail

- **Measured:** sandbox memory and CPU for agent tasks on datacenter servers.
- **Setup:** Ambar: 100 SWE-bench Verified and 100 DABStep tasks with Qwen3-235B-A22B-Instruct on 8 A100s, and eight one-day sandbox workloads. AgentSysBench: 10 applications, sandboxes and engine on one NVIDIA GPU server, in Docker. Published.
- **Result:** Ambar measured a median of 396 MB per container for mini-SWE-agent and 635 MB for a DABStep agent at task end, and half of tasks used under 10.5% and 38% of a core. AgentSysBench reports a median sandbox peak of "about 0.8 GB", and one session peaking at 28 GB "during compilation and unit tests".
- **Source:** Can et al., "Ambar: Memory Management for Agentic AI Sandboxes at Scale", arXiv 2611.35212; Chang et al., "From LLM Inference to Agentic Workloads" (AgentSysBench), arXiv 2608.15127.

### A new sandbox reached the internet and the API server before its NetworkPolicy applied; waiting until it reaches neither cluster DNS nor the internet made a sandbox's start 2.90 s

- **Measured:** what a new sandbox's program reached through the code runner, and the time from its claim to Ready.
- **Setup:** the Strix Halo's CPU, shared with other users; kind v0.33.0, Kubernetes v1.35.8, kindnetd v20260820, agent-sandbox v1.0.12, Python 3.14 in the sandbox, host kernel 7.0.0-42; the check tried each address once a second with a 0.3 s connect timeout; sequential calls, one sandbox at a time. One session.
- **Result:** a new sandbox's program reached 1.1.1.1 on port 443 and the API server, then failed to reach the gateway, though its namespace and agent-sandbox's own policy denied all traffic; a pod started earlier in the namespace was refused all three. Made ready only once it reached neither cluster DNS (TCP 53) nor 1.1.1.1, a sandbox's every connection failed, and it was ready 2.90 s after its claim (1.90–2.92 s, n = 20), against 0.90 s (0.90–1.39 s, n = 10) without the check. With one sandbox in agent-sandbox's warm pool, a call 5 s after the last ran 63 ms after its claim (57–64 ms, n = 15); back to back, the first ran after 65 ms and the next 19 after 0.97 s (0.84–2.09 s). No two calls shared a pod.
- **Date:** 2026-12-02.

## 6. What does Lemonnetes add, or cost, compared with running Lemonade alone?

[Section 3](#3-what-does-keeping-labels-apart-cost) measures the cost of keeping labels apart; below, the gateway's.

### On a Strix Halo's GPU, the gateway added 0.7 ms at the median to a streamed request's first event, TLS handshake included

- **Measured:** 10 pairs of streamed `/v1/messages` requests, one straight to Lemonade's pod and one through the gateway, after a warm-up pair.
- **Setup:** Lemonade 2026.48.3 on Vulkan, llama-server b12233, `radv_clear_lds=true`, Qwen3.6-35B-A3B UD-Q4_K_XL with one slot and 32,768 tokens; the gateway as the chart ran it that day, one replica, same host. Each request a new `curl` process and connection, a new prompt of about 2,000 tokens, `max_tokens` 64: plain HTTP to the pod's port 13305 with Lemonade's key, or HTTPS to the gateway's Service with a person's key. Paths alternated first, pair by pair. One request at a time, no load. One session.
- **Result:** to `message_start`, the direct path took 1.664 s and the gateway added 0.7 ms (p10 −6.9 ms, p90 +6.5 ms); to `message_stop`, 0.5 ms (p10 −8.3, p90 +7.4). Lemonade's own TTFT differed by −2.5 ms between paths. The spread between pairs, about ±7 ms, is ten times the median difference.
- **Date:** 2026-12-01.

### On the CPU, a standard proxy carrying Lemonnetes's checks added 3.1 to 3.5 ms to the first token

- **Measured:** the time to first token through Envoy 1.40.2 and agentgateway 1.7.0, each running a 740-line Rust plugin with Lemonnetes's label routing, field checks, two-band scheduler, and revocation.
- **Setup:** a Strix Halo's CPU; two llama.cpp server containers (build 12464, `--parallel 2 --kv-unified --cache-ram 0`, 4 threads each) serving Qwen2.5-0.5B-Instruct Q4_K_M; 60 fresh connections per path, interleaved. Prototype.
- **Result:** Envoy added 3.1 ms at the median and 4.4 ms at the 95th percentile, 1.2 ms of it the plugin's two hooks over TLS; agentgateway added 3.5 ms. Envoy failed open: when the plugin refused a 5 MiB message and closed its stream, Envoy forwarded the request by the client's own routing header. agentgateway ended cut streams without an error event.
- **Date:** 2026-11-20.

## 7. What does serving from several hosts take?

The first two come from one several-hosts install on 2026-12-02: a K3s v1.37.2+k3s1 server and three agents, the W7900, 860M, and 890M hosts, over 1 GbE, with Lemonade v2026.49.0, zot v2.1.23 on the server, and Qwen3-4B-Instruct-2507 Q4_K_M. The server ran zot, the gateway, and the download Job; its GPU served nothing.

### Over 1 GbE, a 2.5 GB model reached three hosts in 66 s at once from the registry, and a host in 24 s from another host

- **Measured:** the kubelet's pull times for the model's image, 2,497,301,447 bytes.
- **Setup:** one uncompressed file per layer; every host's `registries.yaml` naming the registry under `mirrors`, so the embedded registry is tried first; one run each. One session.
- **Result:** three hosts pulled it at once from zot in 66.1, 66.2, and 66.3 s. With its copy removed, one host pulled it again in 23.8 s, with no request in zot's log, so through K3s's embedded registry from another host. The 104 MB Vulkan build pulled in 3.8 s. The download Job downloaded, checked, packed, and pushed the model and the Vulkan build in about 45 s.
- **Date:** 2026-12-02.

### On the Strix Halo's CPU, switching a host that served alone to several took 124 s; requests failed for 21 s, and one got no answer for 120 s

- **Measured:** requests through the gateway, one every half second, one at a time, while `l8s node add` switched the server to several hosts and then added an agent.
- **Setup:** the Strix Halo's CPU, with K3s v1.37.2+k3s1 in Docker through k3d: a server and two agents, each a container; Lemonade v2026.50.10; Qwen3-0.6B on the CPU at a 4,096-token context, as an engine with no tags and one tagged `finance`; 2 output tokens per request; a 120 s client timeout; CI's e2e-grow job; one run each. One session.
- **Result:** the switch took 124 s, with 173 requests. Requests failed for 21.1 s from 2 s in, as the first upgrade restarted the server's Lemonade. One request, started 92 s in, during the second upgrade, got no answer until the client stopped it at 120 s. On a server serving as several hosts from the start, adding a host took 29 s, with 45 requests, and removing it took 19 s, with 30 requests; none failed.
- **Date:** 2026-12-16.

## What we haven't measured

- **Devices:** discrete GPUs' memory and sharing (beyond the W7900's decode speed in [section 7](#7-what-does-serving-from-several-hosts-take)); NPUs' speed, and an NPU engine per label keeping labels apart; benchmarks on CPU-only hosts; Windows hosts, where Rancher Desktop's K3s gives pods no GPU.
- **Capacity:** the gateway under load (concurrent streams, TLS handshakes, added latency); how many people one host serves, with our runs one request at a time per engine; chat's time between tokens while agents re-read prompts.
- **Agents:** a workspace's memory, CPU, and start time, and Coder's footprint, on a Strix Halo; real agents beside an engine, where every load here is synthetic.
- **Models and memory:** models larger than Qwen3-30B-A3B beyond Qwen3.6-35B-A3B and gpt-oss-120b; a GTT cap above 62.5 GiB; an engine per label against one engine serving several labels.
- **The cache-off cost at 32K, 64K, and 128K tokens:** the longest fully recorded turn is 34,708 tokens (section 3), and cache-off runs reach 17,606.
- **Agent Router (formerly Envoy AI Gateway) v1.3.0 against the gateway** on one host.
- **A host lost under load:** how long requests still reach its engine, and how its streams end.
- **A workstation owner's real applications,** such as a browser, a video call, and a build, and their GPU use beside the engines; and the host's wall power, noise, and heat.
- **The settings Kubernetes derives from pod requests,** instead of hand-written CPU weights; **variation between days**; and **partial-prompt probes** of the prompt cache's timing.
