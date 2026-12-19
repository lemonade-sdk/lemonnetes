# The pdf-to-podcast blueprint's app and worker image: AMD's, with fixes for the vulnerabilities a scan finds in it,
# and its chat client's limit of 150 seconds a request raised to 900, the gateway's 300 seconds' wait for a slot and
# 600 for the answer. A whole document's outline and dialogue take longer than 150 seconds on a busy or slow engine,
# and the pipeline then fails.
# docker build -t l8s-bp-pdf-to-podcast:0.3.0 deploy/blueprints/pdf-to-podcast/image
# requirements.txt is AMD's app/requirements.txt at the commit the playbook names, with the docling, torch, and
# torchvision AMD's Dockerfile adds, moved past their pins only as far as constraints.txt needs. It starts as the
# base image's pip freeze, since uv keeps the versions it finds in the file it writes:
#   docker run --rm --entrypoint pip BASE freeze > requirements.txt
#   { curl -fsSL https://raw.githubusercontent.com/amd-enterprise-ai/solution-blueprints/COMMIT/solution-blueprints/pdf-to-podcast/app/requirements.txt;
#     printf '%s\n' docling==2.64.1 torch==2.9.1 torchvision==0.24.1; } | grep -v '^#' | sed 's/==/>=/' |
#   uv pip compile - --constraint constraints.txt --resolution lowest-direct --python-version 3.12
#     --python-platform x86_64-unknown-linux-gnu --extra-index-url https://download.pytorch.org/whl/cpu
#     --index-strategy unsafe-best-match --generate-hashes --no-header --no-annotate -o requirements.txt
FROM docker.io/amdenterpriseai/image-aimsb-pdf-to-podcast-application:0.3.0@sha256:7ad08461b24d798380cbf783470d14530022f0bdf5e77780197aacaf53ef9df0
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from one Debian snapshot, with its security fixes, so a rebuild installs the same versions, and apt
# checks the snapshot's signature. Move the date when a scan finds a fixed vulnerability. The kernel's headers go,
# with the compilers and -dev packages that need them, which nothing here runs.
RUN sed -i -E 's|^URIs: http://deb.debian.org/(debian(-security)?)$|URIs: http://snapshot.debian.org/archive/\1/20261216T160000Z|' \
      /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot \
  && apt-get update \
  && apt-get upgrade -y \
  && apt-get purge -y --auto-remove linux-libc-dev \
  && rm -rf /var/lib/apt/lists/* /var/log/apt /var/log/alternatives.log /var/log/dpkg.log /var/cache/ldconfig/aux-cache
COPY requirements.txt /tmp/requirements.txt
# docling's newer releases move its code into docling-slim, so the old docling goes first: removed after, it takes
# the files the two share with it.
RUN pip uninstall -y --root-user-action=ignore docling \
  && pip install --no-cache-dir --no-compile --disable-pip-version-check --root-user-action=ignore \
      --require-hashes --only-binary=:all: --extra-index-url https://download.pytorch.org/whl/cpu -r /tmp/requirements.txt \
  && rm /tmp/requirements.txt \
  && pip check \
  && cd /app && PYTHONDONTWRITEBYTECODE=1 APP_LLM_URL=http://unused APP_TTS_BASE_URL=http://unused python -c 'import main, infrastructure.celery_tasks'
RUN sed -i 's/^    timeout: float = 150\.0$/    timeout: float = 900.0/' /app/agent/chat_llm.py \
  && grep -qx '    timeout: float = 900.0' /app/agent/chat_llm.py
# torch names its cache after the user, by getpwuid, and fails on importing docling's models without a passwd entry.
RUN echo 'app:x:1000:1000::/tmp:/usr/sbin/nologin' >> /etc/passwd \
  && echo 'app:x:1000:' >> /etc/group
# pip's vendored setuptools 70.3.0 fails the scan, and nothing runs pip once the image is built.
RUN pip uninstall -y --root-user-action=ignore pip
ENV HOME=/tmp PYTHONDONTWRITEBYTECODE=1
USER 1000:1000
