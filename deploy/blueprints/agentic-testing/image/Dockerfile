# The agentic-testing blueprint's UI: the packages its chart installs as it starts, installed here, so the chart's
# pip install finds them all and downloads nothing. docker build -t l8s-bp-agentic-testing deploy/blueprints/agentic-testing/image
# requirements.txt comes from the blueprint's own, at the commit its playbook names, with overrides.txt's fixes:
#   curl -fsSL https://raw.githubusercontent.com/amd-enterprise-ai/solution-blueprints/COMMIT/solution-blueprints/agentic-testing/src/requirements.txt |
#   uv pip compile - --override overrides.txt --universal --python-version 3.13 --generate-hashes --no-header --no-annotate -o requirements.txt
FROM docker.io/library/python:3.13-slim-trixie@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7
COPY requirements.txt /tmp/requirements.txt
# --no-deps here, and PIP_NO_DEPS for the chart's pip install, since streamlit 1.61.0 asks for a pillow below the
# one overrides.txt names.
RUN pip install --no-cache-dir --no-compile --disable-pip-version-check --root-user-action=ignore \
      --require-hashes --only-binary=:all: --no-deps -r /tmp/requirements.txt \
    && rm /tmp/requirements.txt
ENV HOME=/tmp PIP_NO_INDEX=1 PIP_NO_DEPS=1 PIP_DISABLE_PIP_VERSION_CHECK=1 PYTHONDONTWRITEBYTECODE=1
WORKDIR /app
USER 1000:1000
