# Plasm's Qwen4-35B-A3B continuous-batching engine for a Strix Halo's GPU (gfx1151), with Plasm's own OpenAI front,
# as a replica engine's image: docker build -t l8s-plasm deploy/plasm
# The engine holds MAX_SLOTS requests of MAX_SEQ positions each, from the build: --build-arg MAX_SEQ=<a multiple of
# 1024> --build-arg MAX_SLOTS=<n>.
# docs/playbooks/plasm.md loads it into K3s and serves it.
FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS build
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from the Debian snapshot the base image was built from, so a rebuild gets the same ones. That's HTTP,
# at the address the base's sources name in a comment, since the image has no CA certificates yet, and apt checks the
# snapshot's signature.
RUN sed -i "/^# http:\/\/snapshot/{s/^# /URIs: /;n;d}" /etc/apt/sources.list.d/debian.sources; \
    echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates curl git gcc libc6-dev binutils make xz-utils zstd python3 python3-numpy; \
    rm -rf /var/lib/apt/lists/*
# AMD's LLVM 23, which Plasm's README names, for its native gfx1151 kernels, which LLVM's own releases refuse in
# gfx11's 16-bit forms. Its assembler, disassembler, linker, and the libraries they load come from TheRock's build
# for gfx1151, in this stage alone: the first of these that answers with its SHA-256. repo.amd.com refuses GitHub's
# runners (403), and TheRock's public bucket holds no 7.14.1.
RUN for source in \
      "0a724aed8cd30c410bc9a70f216c921d9e135ffc0b64317b9d4ef8b9ad2a877b https://therock-nightly-tarball.s3.amazonaws.com/therock-dist-linux-gfx1151-7.14.0a20260612.tar.gz" \
      "c40e8f2bd6630a7d11557c762b99c6fa8afb04c9bd0e51ed1675ee1ca24afb00 https://repo.amd.com/rocm/tarball/therock-dist-linux-gfx1151-7.14.1.tar.gz"; do \
      if curl -fsSL --retry 3 --retry-all-errors -o /therock.tar.gz "${source#* }" && \
        echo "${source%% *}  /therock.tar.gz" | sha256sum -c -; then \
        break; \
      fi; \
      rm -f /therock.tar.gz; \
    done; \
    [ -e /therock.tar.gz ] || { echo "no source gave TheRock's tarball with its SHA-256" >&2; exit 1; }; \
    mkdir /therock; \
    tar -xzf /therock.tar.gz -C /therock ./lib/llvm/bin/llvm-mc ./lib/llvm/bin/llvm-objdump ./lib/llvm/bin/lld \
      ./lib/llvm/bin/ld.lld ./lib/llvm/lib/libLLVM.so.23.0git ./lib/rocm_sysdeps/lib/librocm_sysdeps_z.so.1 \
      ./lib/rocm_sysdeps/lib/librocm_sysdeps_z.so.1.3.2 ./lib/rocm_sysdeps/lib/librocm_sysdeps_zstd.so.1 \
      ./lib/rocm_sysdeps/lib/librocm_sysdeps_zstd.so.1.5.7; \
    rm /therock.tar.gz; \
    /therock/lib/llvm/bin/llvm-mc --version
# LLVM 23.1.8's own assembler and disassembler, for Plasm's translation of its gfx1201 kernels, whose round trip
# TheRock 7.14.1's refuses for one kernel ("src0 operands must use different VGPR banks"); the translation checks
# its own output byte for byte.
RUN curl -fsSL --retry 5 --retry-all-errors -o /llvm.tar.zst \
      https://github.com/llvm/llvm-project/releases/download/llvmorg-23.1.8/LLVM-23.1.8-Linux-X64.tar.zst; \
    echo "d14d3b1a4aa77813d489e79ea27c9dd8f9d560f6be416ece307dffaf8e3a4c0b  /llvm.tar.zst" | sha256sum -c -; \
    mkdir /llvm; \
    zstd -d --long=31 -c /llvm.tar.zst | tar -x -C /llvm --strip-components=1 \
      LLVM-23.1.8-Linux-X64/bin/llvm-mc LLVM-23.1.8-Linux-X64/bin/llvm-objdump; \
    rm /llvm.tar.zst; \
    /llvm/bin/llvm-mc --version
# NASM 3, which Plasm's gfx12 kernels need; trixie's is 2.16.
RUN curl -fsSL --retry 5 --retry-all-errors -o /nasm.tar.xz https://www.nasm.us/pub/nasm/releasebuilds/3.01/nasm-3.01.tar.xz; \
    echo "b7324cbe86e767b65f26f467ed8b12ad80e124e3ccb89076855c98e43a9eddd4  /nasm.tar.xz" | sha256sum -c -; \
    tar -xJf /nasm.tar.xz -C /; \
    cd /nasm-3.01; \
    ./configure --prefix=/usr/local > /dev/null; \
    make -j"$(nproc)" > /dev/null; \
    make install > /dev/null
# Plasm at a commit; git checks the commit's hash against its content.
ARG PLASM_COMMIT=86e15dd1fcf3231334d48b92be595969e0fb0248
RUN git init -q /plasm; \
    git -C /plasm fetch -q --depth 1 https://github.com/ROCm/plasm.git "$PLASM_COMMIT"; \
    git -C /plasm checkout -q FETCH_HEAD
# llama.cpp v1.1.1's Unicode tables, which Plasm's tokenizer reads at run time, and its license, whose notice they carry.
RUN curl -fsSL --retry 5 --retry-all-errors -o /unicode-data.cpp \
      https://raw.githubusercontent.com/ggml-org/llama.cpp/1579b02545274244eb159d204218d8dfab37baf0/src/unicode-data.cpp; \
    echo "83e7563f59fd92b6a08e09bff60dca3a4909e291a23ad88e06e867990c04e7ee  /unicode-data.cpp" | sha256sum -c -; \
    curl -fsSL --retry 5 --retry-all-errors -o /llama.cpp-LICENSE \
      https://raw.githubusercontent.com/ggml-org/llama.cpp/1579b02545274244eb159d204218d8dfab37baf0/LICENSE; \
    echo "94f29bbed6a22c35b992c5c6ebf0e7c92f13b836b90f36f461c9cf2f0f1d010d  /llama.cpp-LICENSE" | sha256sum -c -
ARG MAX_SEQ=16384
ARG MAX_SLOTS=8
WORKDIR /plasm
# Plasm's own build of its continuous-batching serve engine for gfx1151, with the steps arch/gfx1151/README.md gives,
# the kernels' output directory absolute, since build_kernels.sh runs NASM from each engine's directory; then its
# check that the engine links with no interpreter.
RUN --network=none LLVM=/llvm/bin bash arch/gfx1151/translate/build_kernels.sh -o /plasm/arch/gfx1151/build/isa \
      arch/gfx1151/translate/lists/qwen4_mtp3.txt arch/gfx1151/translate/lists/qwen4_other.txt; \
    export LLVM=/therock/lib/llvm/bin; \
    bash arch/gfx1151/engines/qwen4ctx/build_qsa.sh; \
    bash arch/gfx1151/engines/qwen4ctx/build_lmh.sh; \
    bash arch/gfx1151/engines/qwen4ctx/build_prefill.sh; \
    bash arch/gfx1151/engines/qwen4ctx/pf_gemm/build_pf.sh; \
    bash arch/gfx1151/engines/qwen4ctx/build_dec.sh; \
    bash arch/gfx1151/engines/qwen4ctx/build_q4gemv.sh; \
    bash arch/gfx1151/engines/qwen4ctx/gemv/build_gemv.sh; \
    SERVE_CB=1 MAX_SLOTS="$MAX_SLOTS" PF=1 MAX_SEQ="$MAX_SEQ" bash arch/gfx1151/tools/build_qwen4.sh; \
    ! readelf -lW arch/gfx1151/build/engine/qwen4/build/qwen4_kfd_cb | grep -q INTERP

# Plasm's front is Python's standard library alone.
FROM docker.io/library/python:3.13-slim-trixie@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Debian's security updates since the base image, from the snapshot of this date or the base's, whichever is later, over
# HTTP, as the build stage, and no pip, whose vendored packages the front never imports.
RUN snapshot=$(printf '%s\n' 20261216T000000Z "$(sed -n 's|^# http://snapshot.debian.org/archive/debian/||p' /etc/apt/sources.list.d/debian.sources)" | sort | tail -n 1); \
    sed -i -E "/^# http:\/\/snapshot/{s/^# /URIs: /;s|/[0-9]{8}T[0-9]{6}Z\$|/$snapshot|;n;d}" /etc/apt/sources.list.d/debian.sources; \
    echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot; \
    apt-get update; \
    apt-get upgrade -y; \
    rm -rf /var/lib/apt/lists/*; \
    python3 -m pip uninstall -y --root-user-action=ignore pip
COPY --from=build /plasm/LICENSE /opt/plasm/LICENSE
COPY --from=build --chmod=0755 /plasm/arch/gfx1151/build/engine/qwen4/build/qwen4_kfd_cb /opt/plasm/qwen4_kfd_cb
# The front finds the tokenizer at its own path's ../../../gfx1201/tests/tok.
COPY --from=build /plasm/arch/gfx1151/tools/serve/plasm_openai.py /plasm/arch/gfx1151/tools/serve/muse_glimmer_profile.py /opt/plasm/arch/gfx1151/tools/serve/
COPY --from=build /plasm/arch/gfx1201/tests/tok/tokref.py /plasm/arch/gfx1201/tests/tok/gguf_meta.py /opt/plasm/arch/gfx1201/tests/tok/
COPY --from=build /unicode-data.cpp /opt/plasm/unicode-data.cpp
COPY --from=build /llama.cpp-LICENSE /opt/plasm/LICENSE.llama.cpp
COPY --chmod=0755 entrypoint.sh /opt/plasm/entrypoint.sh
RUN useradd --uid 10001 --user-group --no-create-home --home-dir /tmp plasm
USER 10001
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
ENTRYPOINT ["/opt/plasm/entrypoint.sh"]
