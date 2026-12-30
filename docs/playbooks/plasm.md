# Serve a model with Plasm

[Plasm](https://github.com/ROCm/plasm) is an inference engine written in x86-64 and AMD GPU assembly, which drives the GPU through the kernel's `/dev/kfd` with no ROCm runtime. Lemonnetes runs it as a replica engine: a server of its own in a pod of its own, holding the whole GPU, behind the gateway, with no Lemonade ([how replica engines work](../design.md#replica-engines)). Plasm is new, unreleased, and unaudited, so treat this as a prototype on a prototype.

What runs where, on one host:

- **The gateway**, as in every install: keys, labels, the queue, and the only way in.
- **One pod per engine**, running Plasm's own OpenAI front, `plasm_openai.py`, which starts Plasm's continuous-batching engine, `qwen4_kfd_cb`, and passes it up to 8 requests at once. The pod gets the host's GPU from AMD's device plugin, and the model's files from the models' volume, read-only.
- **No Lemonade.** A release whose models are all replicas runs none, so `l8s models load` and `unload` have nothing to do; a release serves Lemonade's models or replicas, not both, for now.

## What you need

- **A Strix Halo (gfx1151), on Linux x86-64, as the host's only GPU.** Plasm builds its serve engine for gfx1151 alone, and its gfx1151 runtime opens the first GPU in the host's topology, with no way to name another; the image's entrypoint refuses to start, saying why, on any other GPU or a second one. This playbook ran on Linux 7.0.
- **One host.** Replica engines don't run with `hostKinds` yet.
- **K3s allowed to lock memory.** Plasm locks an 11.1 GiB copy of the model's per-token tables in memory, so decode never waits on a page fault. A pod gets the locked-memory limit of K3s's own service, 8 MiB by default, and Pod Security lets no pod raise it, so raise K3s's:

  ```bash
  sudo mkdir -p /etc/systemd/system/k3s.service.d
  printf '[Service]\nLimitMEMLOCK=infinity\n' | sudo tee /etc/systemd/system/k3s.service.d/memlock.conf
  sudo systemctl daemon-reload
  sudo systemctl restart k3s
  ```

  Without it, Plasm logs `PLE_RESIDENT could not mlock` and serves the tables from the page cache instead, where decode can take page faults when memory runs short.
- **Docker, or another image builder,** to build the image, which nothing publishes yet.
- **About 36 GB of disk** for the model's files, 35.2 GB as Hugging Face lists them, and about 32 GiB of GTT, the GPU's share of the host's memory: on a Strix Halo the engine as built used 32,021 MiB, its 21.7 GiB of weights and its 8 slots' context.

## Build the image

The image builds Plasm from source at the commit its [Dockerfile](../../deploy/plasm/Dockerfile) pins, on the CPU, with the toolchain Plasm's gfx1151 kernels need, each checked by SHA-256: LLVM 23.1.8 for their translation from Plasm's gfx1201 kernels, AMD's LLVM 23 from TheRock for the native ones, and NASM 3.01, and carries only Plasm's engine, front, and tokenizer, and llama.cpp's Unicode tables. TheRock's comes from its 7.14.0a20260612 nightly in its public bucket, or else its 7.14.1 release from repo.amd.com, which refuses some networks, such as GitHub's runners. Its 8 slots of 16,384 positions each are fixed at build, the context as far as Plasm measured its output against llama.cpp's; `--build-arg MAX_SLOTS=<n>` and `--build-arg MAX_SEQ=<a multiple of 1024>` build others.

```bash
docker build -t l8s-plasm:dev deploy/plasm
```

Then give it to K3s, which imports an image from its images folder, and read its digest there:

```bash
docker save l8s-plasm:dev | sudo install -D -m 600 /dev/stdin /var/lib/rancher/k3s/agent/images/l8s-plasm.tar
until sudo k3s ctr -n k8s.io images ls -q | grep -qx docker.io/library/l8s-plasm:dev; do sleep 2; done
sudo k3s ctr -n k8s.io images ls name==docker.io/library/l8s-plasm:dev
```

## Install

Name the image by the digest that last command printed, in a values file:

```yaml
# plasm.yaml
models:
  - name: Qwen4-35B-A3B-Plasm
    recipe: plasm
    replica:
      image: docker.io/library/l8s-plasm:dev@sha256:<the digest>
      slots: 8
      routes: [/v1/chat/completions]
      devices: {amd.com/gpu: 1}
      memoryMiB: 16384
    checkpoints:
      main:
        checkpoint: unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M
        revision: "3260a77d6f04ad2a5b227b1915b6a1d148140fad"
        files:
          UD-Q4_K_M/Qwen4-35B-A3B-UD-Q4_K_M-00001-of-00002.gguf: "d37d19099ff3c2eebc58c0bea9e0919fb4a1a4697d61e6081660762489b5f433"
          UD-Q4_K_M/Qwen4-35B-A3B-UD-Q4_K_M-00002-of-00002.gguf: "419b93856e79a6f2338160d98d3b6b75042c57786af92c3010405b7b808dc4b4"
```

- **`slots`:** 8, the requests the image's engine runs at once; the gateway queues the rest, up to 32.
- **`routes`:** chat completions alone, which is all Plasm's front serves; the gateway refuses the others with `route_not_served`.
- **`devices`:** the whole GPU, by the name the device plugin gives it, such as `amd.com/gpu-8060s` under product naming.
- **`memoryMiB`:** the pod's host memory, its request and its limit, which holds the 11.1 GiB of locked tables beside the front and the engine: on a Strix Halo the pod used 11,574 MiB at most.
- **Engines:** with none declared, the model gets one for keys with no tags; one engine per label, as with Lemonade.

Then install, as the Quickstart's [Install](quickstart.md#1-install) does:

```bash
l8s install --values plasm.yaml
```

The pod waits for its files, so place them while `l8s install` waits, from another terminal.

## Place the model's files

Nothing downloads a replica's files yet: place them on the models' volume, in the Hugging Face cache's layout, at the revision values pin. The pod checks each file against its SHA-256 before Plasm starts, and refuses any that differ. On one host, K3s keeps the volume in a directory of the host's, which this reads from the volume and writes to with sudo, fetching each file the release's replica models pin and checking it first:

```bash
kubectl -n lemonade wait --for=jsonpath='{.status.phase}'=Bound pvc/lemonade-models --timeout=10m
volume=$(kubectl -n lemonade get pvc lemonade-models -o jsonpath='{.spec.volumeName}')
dir=$(kubectl get pv "$volume" -o jsonpath='{.spec.local.path}{.spec.hostPath.path}')
kubectl -n lemonade get l8smodel -o go-template='{{range .items}}{{if eq .spec.engine "Replica"}}{{range .spec.checkpoints}}{{if eq .role "main"}}{{$main := .}}{{range $path, $sha256 := .files}}{{$main.checkpoint}} {{$main.revision}} {{$sha256}} {{$path}}{{"\n"}}{{end}}{{end}}{{end}}{{end}}{{end}}' |
  while read -r checkpoint revision sha256 path; do
    repo=${checkpoint%%:*}
    file=$dir/.cache/huggingface/hub/models--${repo//\//--}/snapshots/$revision/$path
    if sudo test -f "$file" && echo "$sha256  $file" | sudo sha256sum --check --quiet; then continue; fi
    if ! { curl -fL --retry 5 -o "$HOME/l8s-model-file" "https://huggingface.co/$repo/resolve/$revision/$path" &&
      echo "$sha256  $HOME/l8s-model-file" | sha256sum --check &&
      sudo install -D -m 644 "$HOME/l8s-model-file" "$file"; }; then
      rm -f "$HOME/l8s-model-file"
      echo "l8s: $path didn't download or doesn't match its SHA-256; stopped" >&2
      exit 1
    fi
    rm "$HOME/l8s-model-file"
  done
```

A gated model's files need your Hugging Face token: add `-H "Authorization: Bearer $HF_TOKEN"` to `curl`. A model removed from values leaves its files on the volume; delete its `models--<org>--<repository>` directory there with `sudo rm -r`.

## Check it

`l8s status` lists the engine's server as `Replica <engine>`, and the engine with its one slot. Then ask it something with a key, as [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) issues one:

```bash
curl --cacert "$L8S_CA" https://localhost:13308/v1/chat/completions -H "Authorization: Bearer $L8S_KEY" -H "Content-Type: application/json" -d '{"model": "Qwen4-35B-A3B-Plasm", "messages": [{"role": "user", "content": "What is 17 times 23?"}]}'
```

`l8s logs replica` prints Plasm's: the front's line once the engine has loaded, and each request's.

## What it does and doesn't

- **One model,** Qwen4-35B-A3B, the one Plasm's gfx1151 serve engine runs.
- **Up to 8 requests at once, with sampling:** `temperature`, `top_p`, `top_k`, `min_p`, and `seed` reach Plasm, and the same seed gives the same answer.
- **Chat completions only,** with no tools: no Responses API or Messages API, so no Claude Code or other agent that needs them, and no tool calls. A converter is on the [roadmap](../../ROADMAP.md#engines-and-hardware), with the rest of what replica engines don't do yet.
- **No prompt cache:** each request starts from an empty context, so each turn of a conversation reads it all again, and a request's time to first token doesn't show whether someone sent its prompt before.
- **A context fixed at build,** 16,384 positions, of which a request, prompt and answer together, gets 16,380; a longer one gets Plasm's 400.
- **A stream stops when its client leaves:** the gateway closes its connection, Plasm cancels it, and its slot goes to the next request. An answer that isn't streamed can't be cancelled: it runs to `max_tokens`, and the gateway holds its slot until then, so the next request waits in the gateway, not inside Plasm.
- **Its errors:** a context too long for the build answers 400 with `error.code` `context_length_exceeded`; any other request Plasm refuses, 400 with `error.code` 400, its message saying which.
- **Health:** `/health` answers 503 while the model loads and once the engine process has died. The pod is unready then, and Kubernetes restarts a container whose engine died after 30 s, or that hasn't loaded in 30 minutes.
- **A failed start:** Plasm's README reports that some engine starts fail on gfx1151 with exit status 3, which we haven't measured; Kubernetes starts the container again.
- **A rollout waits:** each change stops the pod, after `drainSeconds` for its open answers, then loads the model again; requests wait up to `gateway.holdSeconds` meanwhile.
- **Linux, x86-64, one host, the whole GPU,** so one Plasm engine, and so one label, per Strix Halo.

## Measure it

[measure-engines.py](../../.github/scripts/measure-engines.py) measures one engine through the gateway, on its own host, for findings on one host rather than a comparison: GPU memory, GPU busy, and package power from the GPU's sysfs, the pod's CPU and memory from its cgroup, at idle and under load, its load time, and then time to first token, prompt and decode tokens per second, and the pod's major page faults, for a short prompt and prompts of about 128, 1,024, 4,096, and 16,000 tokens, one request at a time, 256 new tokens each, over 5 runs. A run that fails, by an error, a broken stream or connection, an end without `[DONE]`, or no token counts, counts in no figure, its resource readings included, and ends the measuring, since a replica may go on answering it: the table counts it as failed, the script names why and exits 1. The lengths and the new tokens follow Plasm's own gfx1151 benchmark, so the numbers sit beside its own; the prompts are the script's. Run it on the host, with a key the engine serves; `--note` records what it can't read, such as the versions:

```bash
pod=$(kubectl -n lemonade get pod -l app.kubernetes.io/component=replica -o jsonpath='{.items[0].metadata.name}')
python3 -I .github/scripts/measure-engines.py --gateway https://localhost:13308 --ca "$L8S_CA" --key-file <(printf '%s' "$L8S_KEY") --model Qwen4-35B-A3B-Plasm --pod "lemonade/$pod" --card /sys/class/drm/card1/device --note "Plasm, MAX_SEQ 16384, MAX_SLOTS 8"
```

On a Strix Halo, with Linux 7.0, K3s v1.37.2, and the tables locked, one request at a time, 5 runs each:

| Prompt | Time to first token | Prompt tok/s | Decode tok/s |
| --- | ---: | ---: | ---: |
| short, 57 tokens | 0.13 s | 430 | 93.5 |
| 128 | 0.17 s | 785 | 142.5 |
| 1,024 | 0.46 s | 2,275 | 144.1 |
| 4,096 | 1.58 s | 2,606 | 138.7 |
| 16,000 | 6.34 s | 2,527 | 135.7 |

The engine held 32,021 MiB of GTT and the pod 11,574 MiB of host memory, with no major page faults. With 8 requests of 256 tokens at once, it decoded 244.9 tok/s in all, 32.3 for each, and a 9th waited in the gateway.

The same model on Lemonade's llama.cpp is the same files declared as a Lemonade model, in a release of its own, installed once the Plasm release is uninstalled with `helm -n lemonade uninstall lemonade`, which keeps the models' volume.
