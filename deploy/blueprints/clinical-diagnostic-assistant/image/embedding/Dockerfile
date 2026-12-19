# The clinical-diagnostic-assistant blueprint's embedding image: AMD's, with fixes for the vulnerabilities a scan
# finds in it, torch past the torch.load bypass of CVE-2025-32434 among them, and SapBERT loaded at the commit
# HF_MODEL_REVISION names, in place of whatever main holds.
# docker build -t l8s-bp-clinical-diagnostic-assistant-embedding:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/embedding
# requirements.txt is AMD's services/embedding/requirements.txt at the commit the playbook names, moved past its pins
# only as far as constraints.txt needs. It starts as the base image's pip list, since uv keeps the versions it finds in
# the file it writes:
#   docker run --rm --entrypoint pip BASE list --format freeze > requirements.txt
#   { curl -fsSL https://raw.githubusercontent.com/amd-enterprise-ai/solution-blueprints/COMMIT/solution-blueprints/clinical-diagnostic-assistant/services/embedding/requirements.txt;
#     echo setuptools; } | grep -v '^#' | sed 's/==/>=/' |
#   uv pip compile - --constraint constraints.txt --resolution lowest-direct --python-version 3.11
#     --python-platform x86_64-unknown-linux-gnu --extra-index-url https://download.pytorch.org/whl/cpu
#     --index-strategy unsafe-best-match --generate-hashes --no-header --no-annotate -o requirements.txt
FROM docker.io/amdenterpriseai/image-aimsb-clinical-diagnostic-assistant-embedding:0.2.3@sha256:48e102290c5233937983c83e444b78d7021f677597adbacdf3a4e7f9810510bf
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
USER root
# Bytecode Python writes as it runs carries build times, so a rebuild would differ.
ENV PYTHONDONTWRITEBYTECODE=1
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
      --require-hashes --only-binary=:all: --extra-index-url https://download.pytorch.org/whl/cpu -r /tmp/requirements.txt \
  && rm /tmp/requirements.txt \
  && pip check
RUN sed -i -e 's/^            self._tokenizer = AutoTokenizer.from_pretrained(model_id)$/            self._tokenizer = AutoTokenizer.from_pretrained(model_id, revision=os.environ["HF_MODEL_REVISION"])/' \
      -e 's/^            self._model = AutoModel.from_pretrained(model_id)$/            self._model = AutoModel.from_pretrained(model_id, revision=os.environ["HF_MODEL_REVISION"])/' \
      /app/app/providers/hf_provider.py \
  && [ "$(grep -cF 'from_pretrained(model_id, revision=os.environ["HF_MODEL_REVISION"])' /app/app/providers/hf_provider.py)" = 2 ] \
  && cd /app && python -c 'import app.main, app.providers.hf_provider, transformers'
USER 1000:1000
