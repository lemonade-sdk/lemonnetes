# GAS, unmodified, laid out as its installer lays out /opt/gas, for the chart's GAS session pods and signers:
# docker build -t l8s-gas deploy/gas. Everything it downloads is checked against a pinned SHA-256.
FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS debian
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one moment of Debian's snapshot archive, its security updates included, so a rebuild installs the
# same versions. That's HTTP, since the image has no CA certificates yet, and apt checks the snapshot's signature.
RUN sed -i -E 's|^URIs: http://deb.debian.org/(debian(-security)?)$|URIs: http://snapshot.debian.org/archive/\1/20261229T000000Z|' \
      /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot

FROM debian AS build
RUN --mount=type=cache,target=/var/lib/apt/lists,sharing=locked --mount=type=tmpfs,target=/var/log \
    apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates curl gcc g++ git libc6-dev make python3 xz-utils
ENV CURL="curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20"
WORKDIR /build
# GAS's release: its stack, and the AXIS, sandbox helper, and microVM it built in CI, as its SHA256SUMS lists them.
RUN $CURL -o gas.tgz https://github.com/silogen/GAS/releases/download/v0.2.0/gas-v0.2.0-linux-x86_64.tar.gz \
  && echo "ed843d183db8592810ad18d402d7952fd2973f4ffc2977e0ba786857571d500e  gas.tgz" | sha256sum -c - \
  && mkdir gas && tar -xzf gas.tgz -C gas --strip-components=1 \
  && (cd gas && grep -E '  (prebuilt/(axis|microvm)/|stack/isolation_sandbox/target/release/)' prebuilt/SHA256SUMS | sha256sum -c --quiet -)
# The Node GAS pins (stack/platforms/halo/versions.env).
RUN $CURL -o node.txz https://nodejs.org/dist/v22.23.3/node-v22.23.3-linux-x64.tar.xz \
  && echo "df450af89261115ef9f9e3830c3eeb2cc9213b63c720b1af623cb5dcbe2e02de  node.txz" | sha256sum -c - \
  && mkdir node && tar -xJf node.txz -C node --strip-components=1
# The gateway's npm packages, as GAS's package-lock.json pins them; better-sqlite3 builds here.
RUN cd gas/stack && PATH=/build/node/bin:$PATH npm ci --omit=dev --no-audit --no-fund
# Claude Code, which GAS pins, for the microVM's read-only harness drive, packed by GAS's own script.
RUN $CURL -o claude-code.tgz https://registry.npmjs.org/@anthropic-ai/claude-code/-/claude-code-2.1.317.tgz \
  && echo "bf8543506740f8ba36bbec24a5e02937dd8b514237fc951db69d9de394965c74  claude-code.tgz" | sha256sum -c - \
  && $CURL -o claude-native.tgz https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.317.tgz \
  && echo "c33bff413c33274e404cd57378300c6a389558a4e757f9af64539326d1c53fb2  claude-native.tgz" | sha256sum -c - \
  && mkdir -p npm/bin npm/lib/node_modules/@anthropic-ai/claude-code npm/lib/node_modules/@anthropic-ai/claude-code-linux-x64 \
  && tar -xzf claude-code.tgz -C npm/lib/node_modules/@anthropic-ai/claude-code --strip-components=1 \
  && tar -xzf claude-native.tgz -C npm/lib/node_modules/@anthropic-ai/claude-code-linux-x64 --strip-components=1 \
  && ln -s ../lib/node_modules/@anthropic-ai/claude-code-linux-x64/claude npm/bin/claude \
  && cp node/bin/node npm/bin/node \
  && CLAUDE_BIN=/build/npm/bin/claude NODE_BIN=/build/npm/bin/node bash gas/stack/scripts/pack_claude_harness_tree.sh /build/claude-harness
# DefenseClaw and its rule packs, at the release GAS pins.
RUN $CURL -o defenseclaw.tgz https://github.com/cisco-ai-defense/defenseclaw/releases/download/1.0.12/defenseclaw-1.0.12-linux-amd64.tar.gz \
  && echo "4e75ad437855c9aaba1f1f488cdeeb6326ca1346f91cd1e781d7df90950862b0  defenseclaw.tgz" | sha256sum -c - \
  && tar -xzf defenseclaw.tgz defenseclaw-gateway \
  && git init -q defenseclaw && git -C defenseclaw fetch -q --depth 1 https://github.com/cisco-ai-defense/defenseclaw.git b27e7c6619263565c89f69eacba92f8ba271cd70 \
  && git -C defenseclaw checkout -q FETCH_HEAD -- policies
# /opt/gas, as install_service_accounts.sh stages it.
RUN install -d -m 0755 /opt/gas/bin /opt/gas/stack /opt/gas/microvm /opt/gas/repos/defenseclaw \
  && tar -C gas/stack --exclude=./isolation_sandbox/target --exclude=./.git -cf - . | tar -C /opt/gas/stack --no-same-owner -xf - \
  && install -m 0755 node/bin/node /opt/gas/bin/node \
  && install -m 0755 gas/stack/platforms/halo/gas.sh /opt/gas/bin/gas \
  && install -m 0755 gas/stack/isolation_sandbox/target/release/sandbox-helper /opt/gas/bin/sandbox-helper \
  && install -m 0755 gas/stack/isolation_sandbox/target/release/axis-channel /opt/gas/bin/axis-channel \
  && install -m 0644 gas/stack/isolation_sandbox/target/release/libaxis_channel.so /opt/gas/bin/libaxis_channel.so \
  && install -m 0755 gas/prebuilt/axis/axis gas/prebuilt/axis/axis-seccomp-launcher gas/prebuilt/axis/axis-netns-helper /opt/gas/bin/ \
  && install -m 0755 gas/prebuilt/microvm/firecracker /opt/gas/microvm/firecracker \
  && install -m 0644 gas/prebuilt/microvm/vmlinux gas/prebuilt/microvm/rootfs.ext4 /opt/gas/microvm/ \
  && cp -rL claude-harness /opt/gas/microvm/claude-harness \
  && install -m 0755 defenseclaw-gateway /opt/gas/bin/defenseclaw-gateway \
  && cp -r defenseclaw/policies /opt/gas/repos/defenseclaw/policies \
  && cc -O2 -std=c11 -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=2 -fstack-protector-strong -fPIE -pie -Wl,-z,relro,-z,now \
       -o /opt/gas/bin/gas-peercred gas/stack/shared/peercred.c \
  && cp gas/.gas-ref /opt/gas/.gas-ref \
  && chmod -R u+rwX,go+rX,go-w /opt/gas

FROM debian
RUN --mount=type=cache,target=/var/lib/apt/lists,sharing=locked --mount=type=tmpfs,target=/var/log \
    apt-get update \
  && apt-get upgrade -y \
  && apt-get install -y --no-install-recommends ca-certificates e2fsprogs python3 tar tpm2-tools
COPY --from=build /opt/gas /opt/gas
# The tpm2_sign GAS runs in a session pod, ahead of tpm2-tools' on the PATH the chart sets, and the host's signer.
COPY --chmod=0755 tpm2_sign /opt/gas/bin/tpm2_sign
# Made first: a COPY's --chmod would give the folder it makes the files' mode, which no account but root could enter.
RUN install -d -m 0755 /opt/l8s
COPY --chmod=0644 signer.py keyfetch.py /opt/l8s/
# GAS's accounts, one per container, and its socket groups, each holding a socket's server and its one client, as
# its installer makes them. Their IDs are above the hosts' own accounts', so login accounts, which GAS refuses to trust
# with its sockets, start above them.
RUN sed -i -e 's/^UID_MIN\s.*/UID_MIN\t\t\t 65000/' -e 's/^UID_MAX\s.*/UID_MAX\t\t\t 65533/' /etc/login.defs \
  && for a in gas-broker:64010 gas-sandbox:64011 gas-policy:64012 gas:64013 gas-console:64014 gas-signer:64015; do \
       groupadd --system --gid "${a#*:}" "${a%%:*}" \
       && useradd --system --uid "${a#*:}" --gid "${a#*:}" --no-create-home --shell /usr/sbin/nologin "${a%%:*}"; \
     done \
  && for g in gas-helper-socket:64020:gas-sandbox,gas gas-broker-gateway:64021:gas-broker,gas \
       gas-broker-helper:64022:gas-broker,gas-sandbox gas-broker-proxy:64023:gas-broker gas-broker-approver:64024:gas-broker \
       gas-channel-socket:64025:gas,gas-sandbox gas-session:64026:gas,gas-console gas-audit:64027:gas-console; do \
       name=${g%%:*} rest=${g#*:} \
       && groupadd --system --gid "${rest%%:*}" "$name" \
       && gpasswd -M "${rest#*:}" "$name"; \
     done \
  && install -d -o gas-policy -g gas-policy -m 0700 /var/lib/gas-policy /var/lib/gas-policy/home
USER 64013:64013
