# The deskside secure agent gateway: AMD's inference proxy and MCP connector, AXIS built from the commit the blueprint
# pins, and Claude Code. Its playbook builds it as l8s-bp-deskside-secure-agent-gateway:3.0.3.
# The two lockfiles in stack/ are the blueprint's own, with the fixed versions a scan asked for, within its ranges:
#   npm update --package-lock-only --ignore-scripts @modelcontextprotocol/sdk proxy-addr cross-spawn fast-uri ip-address body-parser
FROM docker.io/library/rust:1.95.0-slim-trixie@sha256:28846ec5a6bcfcddb93f403ba7071bd579787852b2f2ac3839965620e8bd9456 AS axis
ADD --keep-git-dir=false https://github.com/ROCm/axis.git#0224ab0268c09ad862cf73e1bec66e44a0979195 /src
WORKDIR /src
RUN cargo build --release --locked -p axis-cli -p axis-sandbox --bin axis --bin axis-seccomp-launcher

FROM docker.io/library/node:22-trixie-slim@sha256:da924ad3f63821db0b36c849e9bef925fed4201f7d6172944e6c9a2a95f84db2 AS stack
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# The Debian snapshot the base image was built from, as its sources name it, so a rebuild installs the same compiler.
RUN sed -i '/^# http:\/\/snapshot/{s/^# /URIs: /;n;d}' /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot \
  && apt-get update \
  && apt-get install -y --no-install-recommends g++ make patch python3 \
  && rm -rf /var/lib/apt/lists/*
ADD --keep-git-dir=false https://github.com/amd-enterprise-ai/solution-blueprints.git#bb233d0cc997c3da39fd8f5d1263103f2140c466 /src
RUN mv /src/platform-blueprints/deskside-secure-agent-gateway/stack /opt/deskside && rm -rf /src /opt/deskside/artifacts
COPY stack /opt/deskside/
# AMD's setup notes say AUDIT_REQUIRED=1 refuses a call the audit can't record, but no code at the commit reads it: with
# it, the connector refuses a command, and the proxy a model call, while the audit database isn't open.
COPY audit-required.patch /tmp/
RUN patch -d /opt/deskside -p1 < /tmp/audit-required.patch && rm /tmp/audit-required.patch
# better-sqlite3 compiles against the image's own Node headers, instead of downloading a prebuilt binary or headers.
ENV npm_config_build_from_source=true npm_config_nodedir=/usr/local npm_config_audit=false npm_config_fund=false \
  npm_config_update_notifier=false
RUN for d in /opt/deskside /opt/deskside/axis_mcp_connector /opt/deskside/lemonade_proxy; do (cd "$d" && npm ci --omit=dev); done \
  && rm -rf /root/.npm /root/.cache

FROM docker.io/library/node:22-trixie-slim@sha256:da924ad3f63821db0b36c849e9bef925fed4201f7d6172944e6c9a2a95f84db2
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one Debian snapshot, newer than the base's, with its security fixes, so a rebuild installs the
# same versions, and apt checks the snapshot's signature. Move the date when a scan finds a fixed vulnerability.
RUN sed -i -E 's|^URIs: http://deb.debian.org/(debian(-security)?)$|URIs: http://snapshot.debian.org/archive/\1/20261216T000000Z|' \
      /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot \
  && apt-get update \
  && apt-get upgrade -y \
  && rm -rf /var/lib/apt/lists/* /var/log/apt /var/log/alternatives.log /var/log/dpkg.log /var/cache/ldconfig/aux-cache \
  && rm -rf /usr/local/lib/node_modules /usr/local/bin/npm /usr/local/bin/npx /usr/local/bin/corepack
COPY --from=axis /src/target/release/axis /src/target/release/axis-seccomp-launcher /usr/local/bin/
COPY --from=stack /opt/deskside /opt/deskside
ADD --checksum=sha256:7c9da03e96071b6ae1e235cd284e38ac88560270ad0edc3aeaf53eeb2e124511 \
  https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.334.tgz /tmp/claude.tgz
RUN tar -xzf /tmp/claude.tgz -C /usr/local/bin --strip-components=1 package/claude && rm /tmp/claude.tgz
# Root's, so the agent can't change them: Claude Code's only tools are the connector's, which run each command in AXIS.
COPY managed-settings.json managed-mcp.json /etc/claude-code/
ENV AXIS_BIN=/usr/local/bin/axis AXIS_POLICY=/opt/deskside/platforms/halo/axis-policy-native.yaml
USER 1000:1000
