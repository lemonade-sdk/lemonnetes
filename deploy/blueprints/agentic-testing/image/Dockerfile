# The agentic-testing blueprint's UI: the packages its chart installs as it starts, installed here, so its kustomization
# starts the app without the chart's pip install. Its playbook builds it as l8s-bp-agentic-testing:0.5.4.
# requirements.txt comes from the blueprint's own, at the commit its playbook names, with overrides.txt's fixes:
#   curl -fsSL https://raw.githubusercontent.com/amd-enterprise-ai/solution-blueprints/COMMIT/solution-blueprints/agentic-testing/src/requirements.txt |
#   uv pip compile - --override overrides.txt --universal --python-version 3.13 --generate-hashes --no-header --no-annotate -o requirements.txt
FROM docker.io/library/python:3.13-slim-trixie@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Bytecode Python writes as it runs carries build times, so a rebuild would differ.
ENV PYTHONDONTWRITEBYTECODE=1
# Packages come from one Debian snapshot, newer than the base's, with its security fixes, so a rebuild installs the
# same versions, and apt checks the snapshot's signature. Move the date when a scan finds a fixed vulnerability.
RUN sed -i -E 's|^URIs: http://deb.debian.org/(debian(-security)?)$|URIs: http://snapshot.debian.org/archive/\1/20261216T000000Z|' \
      /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot \
  && apt-get update \
  && apt-get upgrade -y \
  && rm -rf /var/lib/apt/lists/* /var/log/apt /var/log/alternatives.log /var/log/dpkg.log /var/cache/ldconfig/aux-cache
COPY requirements.txt /tmp/requirements.txt
# --no-deps, since streamlit 1.61.0 asks for a pillow below the one overrides.txt names. pip's vendored setuptools
# 70.3.0 fails the scan, and nothing runs pip once the image is built.
RUN pip install --no-cache-dir --no-compile --disable-pip-version-check --root-user-action=ignore \
      --require-hashes --only-binary=:all: --no-deps -r /tmp/requirements.txt \
  && rm /tmp/requirements.txt \
  && pip uninstall -y --root-user-action=ignore pip
ENV HOME=/tmp
WORKDIR /app
USER 1000:1000
