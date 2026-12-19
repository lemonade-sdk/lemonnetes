# The autogen-studio blueprint's image: what its chart's start script installs as root, installed here, since its
# pod runs as 1000. Its playbook builds it as l8s-bp-autogen-studio:0.5.9.
# requirements.txt comes from the blueprint's own, at the commit its playbook names:
#   curl -fsSL https://raw.githubusercontent.com/amd-enterprise-ai/solution-blueprints/COMMIT/solution-blueprints/autogen-studio/src/requirements.txt |
#   uv pip compile - --universal --python-version 3.12 --generate-hashes --no-header --no-annotate -o requirements.txt
# Chromium comes from Playwright's own image for the version requirements.txt pins, by digest, since
# playwright install checks no hash of what it downloads.
FROM mcr.microsoft.com/playwright:v1.61.0-noble@sha256:57b65fdc9ceabe0ef613124c7bbe2babcf9362c4d85e382fe3b03604e84b428a AS playwright

# The slim image, since the chart's python:3.12-bookworm holds compilers and kernel headers that nothing here runs.
FROM docker.io/library/python:3.12-slim-bookworm@sha256:44cf1793efa7c7a476bb0f2cff81443f4a072c90c1cb127e2924933daa3e8c64
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
ENV PYTHONDONTWRITEBYTECODE=1
# Packages come from one Debian snapshot, newer than the base's, with its security fixes, so a rebuild installs the
# same versions, and apt checks the snapshot's signature. Move the date when a scan finds a fixed vulnerability.
RUN sed -i -E 's|^URIs: http://deb.debian.org/(debian(-security)?)$|URIs: http://snapshot.debian.org/archive/\1/20261216T000000Z|' \
      /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot
COPY requirements.txt /tmp/requirements.txt
RUN pip install --no-cache-dir --no-compile --disable-pip-version-check --root-user-action=ignore \
      --require-hashes --only-binary=:all: -r /tmp/requirements.txt \
  && rm /tmp/requirements.txt
ENV PLAYWRIGHT_BROWSERS_PATH=/ms-playwright
COPY --from=playwright /ms-playwright/chromium-1228 /ms-playwright/chromium-1228
COPY --from=playwright /ms-playwright/chromium_headless_shell-1228 /ms-playwright/chromium_headless_shell-1228
COPY --from=playwright /ms-playwright/ffmpeg-1011 /ms-playwright/ffmpeg-1011
RUN apt-get update \
  && apt-get upgrade -y \
  && apt-get install -y --no-install-recommends gettext-base \
  && playwright install-deps chromium \
  && rm -rf /var/lib/apt/lists/* /var/log/apt /var/log/alternatives.log /var/log/dpkg.log /var/cache/ldconfig/aux-cache /var/cache/fontconfig/* \
  && install -d -o 1000 -g 1000 /app
# pip's vendored setuptools 70.3.0 fails the scan, and nothing runs pip once the image is built.
RUN pip check \
  && pip uninstall -y --root-user-action=ignore pip
ENV HOME=/tmp
USER 1000:1000
# Fails the build if the copied revisions aren't the ones this Playwright runs.
RUN python3 -c 'from playwright.sync_api import sync_playwright; p = sync_playwright().start(); p.chromium.launch().close(); p.stop()' \
  && rm -rf /tmp/* /tmp/.[!.]*
