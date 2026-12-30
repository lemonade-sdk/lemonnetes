# The agentic-translation blueprint's image, with tiktoken's cl100k_base, which its app downloads to count and
# split text otherwise, and fixes for the vulnerabilities a scan finds in it.
# Its playbook builds it as l8s-bp-agentic-translation:0.8.10.
# requirements.txt is the blueprint's own, at the commit its playbook names, moved past its pins only as far as
# constraints.txt needs, since uv keeps the versions it finds in the file it writes:
#   curl -fsSL -o requirements.txt https://raw.githubusercontent.com/amd-enterprise-ai/solution-blueprints/COMMIT/solution-blueprints/agentic-translation/app/requirements.txt
#   sed 's/==/>=/' requirements.txt | uv pip compile - --constraint constraints.txt --universal --python-version 3.12 --generate-hashes
#     --no-header --no-annotate -o requirements.txt
FROM docker.io/amdenterpriseai/image-aimsb-agentic-translation-application:0.8.10@sha256:3ec74fe0c63e594765eef4795092af2a747427c0508542c5d1af63f44ef7949c
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one Debian snapshot, with its security fixes, so a rebuild installs the same versions, and apt
# checks the snapshot's signature. Move the date when a scan finds a fixed vulnerability.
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
ENV TIKTOKEN_CACHE_DIR=/opt/tiktoken PYTHONDONTWRITEBYTECODE=1
# tiktoken checks the file against the SHA-256 it carries for cl100k_base.
RUN python3 -c 'import tiktoken; tiktoken.get_encoding("cl100k_base")'
# pip's vendored setuptools 70.3.0 fails the scan, and nothing runs pip once the image is built.
RUN pip uninstall -y --root-user-action=ignore pip
ENV HOME=/tmp
USER 1000:1000
