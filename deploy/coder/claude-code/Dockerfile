# The workspace: docker build -t l8s-claude-code deploy/coder/claude-code, with BuildKit, for COPY --chmod.
# Its tools without Claude Code and Codex, as CI checks them: docker build --target tools deploy/coder/claude-code
FROM docker.io/helmunittest/helm-unittest:4.3.2-1.3.0@sha256:417b0cd795f7448a0489d4434997b032074a8c89268abc35f37a334621dd224e AS unittest

FROM docker.io/library/debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS tools
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one moment of Debian's snapshot archive, its security updates included, so a rebuild installs the
# same versions. That's HTTP, since the image has no CA certificates yet, and apt checks the snapshot's signature.
RUN sed -i -E 's|^URIs: http://deb.debian.org/(debian(-security)?)$|URIs: http://snapshot.debian.org/archive/\1/20261216T000000Z|' \
      /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot
# apt's lists in a cache, and the logs and ldconfig cache an install writes in tmpfs, so a rebuild matches byte for byte.
RUN --mount=type=cache,target=/var/lib/apt/lists,sharing=locked --mount=type=tmpfs,target=/var/log \
    --mount=type=tmpfs,target=/var/cache/ldconfig \
    apt-get update \
  && apt-get upgrade -y \
  && apt-get install -y --no-install-recommends ca-certificates curl git procps python3 python3-pytest
RUN curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o /tmp/helm.tgz https://get.helm.sh/helm-v4.3.3-linux-amd64.tar.gz \
  && echo "6cdf79e68da335e67f615c89c9ff090ff4733dbfef5ee8fd5f93ffbdd7460656  /tmp/helm.tgz" | sha256sum -c - \
  && tar -xzf /tmp/helm.tgz -C /usr/local/bin --strip-components=1 linux-amd64/helm \
  && rm /tmp/helm.tgz
RUN curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o /tmp/typos.tgz https://github.com/crate-ci/typos/releases/download/v1.53.0/typos-v1.53.0-x86_64-unknown-linux-musl.tar.gz \
  && echo "e9f7ad767336661a22b4977e929bdb8fef3d3d1ddb630e0cace651058e762681  /tmp/typos.tgz" | sha256sum -c - \
  && tar -xzf /tmp/typos.tgz -C /usr/local/bin ./typos \
  && rm /tmp/typos.tgz
# Outside the home folder, which the workspace's volume covers.
ENV HELM_PLUGINS=/usr/local/share/helm/plugins
COPY --from=unittest /usr/local/share/helm/plugins/unittest/plugin.yaml /usr/local/share/helm/plugins/unittest/LICENSE \
  /usr/local/share/helm/plugins/unittest/untt-linux-amd64 /usr/local/share/helm/plugins/unittest/
RUN useradd --uid 1000 --user-group --create-home --shell /bin/bash coder
USER 1000:1000
WORKDIR /home/coder

FROM tools
USER 0:0
RUN curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o /tmp/claude.tgz https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.358.tgz \
  && echo "2da49c7c61ec87f27789f9f2e0cbd40b39a1dffa156f10df74c3e674cd83368a  /tmp/claude.tgz" | sha256sum -c - \
  && tar -xzf /tmp/claude.tgz -C /usr/local/bin --strip-components=1 package/claude \
  && rm /tmp/claude.tgz
# Codex's Linux build from npm, in its package's layout, by which it finds its ripgrep; without its voice libraries.
RUN curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 -o /tmp/codex.tgz https://registry.npmjs.org/@openai/codex/-/codex-0.180.0-linux-x64.tgz \
  && echo "237ce4730665925c4d49d870daf3a26605a24fdc60987abc939c47085ab44571  /tmp/codex.tgz" | sha256sum -c - \
  && mkdir /usr/local/lib/codex \
  && tar -xzf /tmp/codex.tgz -C /usr/local/lib/codex --strip-components=3 --exclude='*/voice/*' package/vendor/x86_64-unknown-linux-musl \
  && ln -s /usr/local/lib/codex/bin/codex /usr/local/bin/codex \
  && rm /tmp/codex.tgz
# Root's, so the agent can't widen its own permissions. ask.json or agentic.json applies only where the template, for
# the workspace's mode, puts it among the managed settings.
COPY managed-settings.json ask.json agentic.json /etc/claude-code/
# Codex's config.toml after the template's model lines, which the template puts at /etc/codex.
COPY codex.toml /etc/claude-code/
# Claude Code takes CLAUDE_CODE_SHELL only at a path with "bash" or "zsh" in it.
COPY --chmod=755 bash.sh /etc/claude-code/bash
# Ahead of /usr/bin on PATH, for every git Claude Code and its commands run.
COPY --chmod=755 git /usr/local/bin/git
# The shell's startup files, which the template mounts read-only over the home folder's, so a session can't add a
# command to every shell's start; add a team's own lines to them here. None reads a file in the home folder: Debian's
# .bashrc without ~/.bash_aliases and ~/.dircolors, its .profile without ~/bin and ~/.local/bin on PATH, and a
# .bash_profile, read before .profile, that reads .profile.
RUN sed -i -e '/^# Alias definitions\./,/^fi$/d' -e 's|test -r ~/.dircolors && eval "$(dircolors -b ~/.dircolors)" \|\| ||' \
    /etc/skel/.bashrc \
  && sed -i '/^# set PATH so it includes user/,/^fi$/d' /etc/skel/.profile \
  && printf '%s\n' '# ~/.bash_profile: from the image, as ~/.profile and ~/.bashrc are.' '. "$HOME/.profile"' \
    > /etc/skel/.bash_profile \
  && ! grep -h -v '^ *#' /etc/skel/.bashrc /etc/skel/.profile | grep -e '~/' -e '$HOME/bin' -e '\.local/bin'
# A repository's own config can name programs git runs, even for git status. Config from the environment outranks it
# for these keys, which take one value or, for credential.helper, reset on "". The managed settings' CLAUDE_ENV_FILE
# sets them and HELM_PLUGINS again before each command Claude Code runs, whose shell keeps none of the image's
# variables, so a shell startup file can't unset them there, and codex.toml sets them for Codex's commands.
ENV GIT_PAGER=cat \
  GIT_CONFIG_COUNT=15 \
  GIT_CONFIG_KEY_0=commit.gpgSign GIT_CONFIG_VALUE_0=false \
  GIT_CONFIG_KEY_1=core.askPass GIT_CONFIG_VALUE_1="" \
  GIT_CONFIG_KEY_2=core.attributesFile GIT_CONFIG_VALUE_2=/dev/null \
  GIT_CONFIG_KEY_3=core.editor GIT_CONFIG_VALUE_3=vi \
  GIT_CONFIG_KEY_4=core.fsmonitor GIT_CONFIG_VALUE_4=false \
  GIT_CONFIG_KEY_5=core.hooksPath GIT_CONFIG_VALUE_5=/dev/null \
  GIT_CONFIG_KEY_6=core.sshCommand GIT_CONFIG_VALUE_6=ssh \
  GIT_CONFIG_KEY_7=credential.helper GIT_CONFIG_VALUE_7="" \
  GIT_CONFIG_KEY_8=gpg.program GIT_CONFIG_VALUE_8=gpg \
  GIT_CONFIG_KEY_9=gpg.ssh.program GIT_CONFIG_VALUE_9=ssh-keygen \
  GIT_CONFIG_KEY_10=gpg.x509.program GIT_CONFIG_VALUE_10=gpgsm \
  GIT_CONFIG_KEY_11=log.showSignature GIT_CONFIG_VALUE_11=false \
  GIT_CONFIG_KEY_12=protocol.ext.allow GIT_CONFIG_VALUE_12=never \
  GIT_CONFIG_KEY_13=sequence.editor GIT_CONFIG_VALUE_13=vi \
  GIT_CONFIG_KEY_14=tag.gpgSign GIT_CONFIG_VALUE_14=false
RUN export -p | sed -n -E 's/^declare -x ((GIT_CONFIG_[A-Z_0-9]+|GIT_PAGER|HELM_PLUGINS)=)/export \1/p' > /etc/claude-code/env.sh \
  && export -p | sed -n -E 's/^declare -x (GIT_CONFIG_[A-Z_0-9]+|GIT_PAGER|HELM_PLUGINS)=("[^"]*")$/\1 = \2/p' >> /etc/claude-code/codex.toml
USER 1000:1000
