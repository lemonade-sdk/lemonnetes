# The financial-stock-intelligence blueprint's image: what its chart's start script installs from PyPI at every start,
# installed here, with fixes for the vulnerabilities a scan finds. Its playbook builds it as
# l8s-bp-financial-stock-intelligence:0.6.1.
# requirements.txt is the one in the blueprint's chart 0.6.1, which its playbook unpacks, moved past its pins only as
# far as constraints.txt needs, since uv keeps the versions it finds in the file it writes:
#   grep -v '^#' ../chart/charts/aimsb-financial-stock-intelligence/src/requirements.txt > requirements.txt
#   sed 's/==/>=/' requirements.txt | uv pip compile - --constraint constraints.txt --universal --python-version 3.12 --generate-hashes
#     --no-header --no-annotate -o requirements.txt
FROM docker.io/library/python:3.12-slim-trixie@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one Debian snapshot, newer than the base's, with its security fixes, so a rebuild installs the
# same versions, and apt checks the snapshot's signature. Move the date when a scan finds a fixed vulnerability.
RUN sed -i -E 's|^URIs: http://deb.debian.org/(debian(-security)?)$|URIs: http://snapshot.debian.org/archive/\1/20261216T000000Z|' \
      /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot \
  && apt-get update \
  && apt-get upgrade -y \
  && rm -rf /var/lib/apt/lists/* /var/log/apt /var/log/alternatives.log /var/log/dpkg.log /var/cache/ldconfig/aux-cache
COPY requirements.txt /tmp/requirements.txt
RUN pip install --no-cache-dir --no-compile --disable-pip-version-check --root-user-action=ignore \
      --require-hashes --only-binary=:all: -r /tmp/requirements.txt \
  && rm /tmp/requirements.txt \
  && pip check
ENV PYTHONDONTWRITEBYTECODE=1 HOME=/tmp
USER 1000:1000
