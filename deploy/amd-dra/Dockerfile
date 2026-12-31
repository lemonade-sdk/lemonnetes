# AMD's DRA driver for GPUs, ROCm/k8s-gpu-dra-driver, built from a commit on its main branch that shares a whole GPU
# between claims by memory (WholeGPUSharing), which no release carries yet: docker build -t l8s-amd-dra deploy/amd-dra
# docs/playbooks/gpu-sharing.md loads it into K3s and installs the driver's chart from the same commit.
FROM docker.io/library/golang:1.27.5-bookworm@sha256:d545147393d9f53226bb60624f0f53a6173493c9d3eb456ec800e15b9152036e AS build
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Temporary: once a ROCm release carries #148, use ROCm's published image, and delete this directory's build and CI's amd-dra-image job.
# The driver at a commit; git checks the commit's hash against its content.
ARG DRA_COMMIT=f24346e3757e3956d2ea266dfd7023b2db4f4442
RUN git init -q /src; \
    git -C /src fetch -q --depth 1 https://github.com/ROCm/k8s-gpu-dra-driver.git "$DRA_COMMIT"; \
    git -C /src checkout -q FETCH_HEAD
WORKDIR /src
# Its own build of its two commands, with the Go modules it vendors, so nothing downloads. AMD SMI's libraries, which
# the plugin links, come prebuilt in the source, under third_party/amd_smi, not built here.
RUN --network=none GOTOOLCHAIN=local GOFLAGS=-mod=vendor CGO_ENABLED=1 make PREFIX=/artifacts PROJECT_VERSION="$DRA_COMMIT" cmds

FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# kmod, for the modprobe the driver runs to reload amdgpu after a partition change, and Debian's security updates since
# the base image, from the snapshot of this date or the base's, whichever is later, over HTTP; apt checks its signature.
RUN snapshot=$(printf '%s\n' 20261216T000000Z "$(sed -n 's|^# http://snapshot.debian.org/archive/debian/||p' /etc/apt/sources.list.d/debian.sources)" | sort | tail -n 1); \
    sed -i -E "/^# http:\/\/snapshot/{s/^# /URIs: /;s|/[0-9]{8}T[0-9]{6}Z\$|/$snapshot|;n;d}" /etc/apt/sources.list.d/debian.sources; \
    echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot; \
    apt-get update; \
    apt-get upgrade -y; \
    apt-get install -y --no-install-recommends kmod; \
    rm -rf /var/lib/apt/lists/*
COPY --from=build /src/LICENSE /usr/share/doc/k8s-gpu-dra-driver/LICENSE
COPY --from=build /src/third_party/amd_smi/lib/ /usr/local/lib/amd_smi/
COPY --from=build /artifacts/gpu-kubeletplugin /artifacts/webhook /usr/local/bin/
ENV LD_LIBRARY_PATH=/usr/local/lib/amd_smi
# Every library the two commands link resolves in this image.
RUN ! ldd /usr/local/bin/gpu-kubeletplugin /usr/local/bin/webhook | grep 'not found'
